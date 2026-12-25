import { cursorParams, mailLanguage, request } from "./core";
import type { Edit } from "../lib/editDiff";
import type { ActorSuggestion, AlsoKnownAsItem, BlueskyPrivacy, FollowApprovalSettings, FollowListItem, GoogleLinkStatus, MutedOrBlockedActor, PasskeySummary, ProfileField, ProfileFeedItem, RawNote, RawProfileFeedItem, RemoteFollowSummaryResponse, UserProfile } from "./types";
import { normalizeNote, normalizeProfileFeedItem } from "./types";
import { credentialJson, registrationOptions } from "./webauthn";
import type { RegistrationOptionsJson, WebAuthnEnvelope } from "./webauthn";

/** 二段階認証の設定状態（`GET /account/totp/status`）。 */
export interface TwoFactorStatus {
  /** 認証アプリによる二段階認証が有効か。 */
  enabled: boolean;
  email_enabled: boolean;
  /** このインスタンスがメールを送れるか。 */
  email_available: boolean;
  trusted_devices: number;
}

/** 無停止更新の間は `auto_accept_followed` を知らない古い版のサーバーが応答することがある。 */
type FollowApprovalResponse = Pick<FollowApprovalSettings, "is_locked"> &
  Partial<FollowApprovalSettings>;

export const users = {
  async profile(q: string) {
    const raw = await request<
      Omit<UserProfile, "recent_posts" | "pinned_posts"> & {
        recent_posts?: RawNote[];
        pinned_posts?: RawNote[];
      }
    >("GET", `/users/profile?q=${encodeURIComponent(q)}`);
    // recent_posts / pinned_posts はタイムラインと同じ NoteCard で描画するため Note に正規化（#43, #61）。
    return {
      ...raw,
      recent_posts: (raw.recent_posts ?? []).map(normalizeNote),
      pinned_posts: (raw.pinned_posts ?? []).map(normalizeNote),
    } as UserProfile;
  },
  /** プロフィール画面「投稿」タブの一覧取得（初回・無限スクロール追加ページとも、#64）。
   * `actorId` は `UserProfile.actor_id`（DB未登録のリモートアクターは undefined になり得る）。
   * このユーザーが行った絵文字リアクションイベントも投稿と時系列混合で返す
   * （`includeReactions=true`、ユーザープロフィールページ「投稿」タブの絵文字リアクション
   * イベント混合表示）。 */
  async posts(
    actorId: string,
    params?: {
      limit?: number;
      until_id?: string;
      since_id?: string;
      exclude_direct?: boolean;
      /** 種別の絞り込み（OR）。省略時はすべて。 */
      kinds?: string[];
      /** 添付メディアの絞り込み（AND）。投稿にだけ作用する。 */
      media?: string[];
    },
  ): Promise<ProfileFeedItem[]> {
    const q = cursorParams(params);
    q.set("actor_id", actorId);
    if (params?.exclude_direct) q.set("exclude_direct", "true");
    q.set("include_reactions", "true");
    if (params?.kinds?.length) q.set("kinds", params.kinds.join(","));
    if (params?.media?.length) q.set("media", params.media.join(","));
    const rows = await request<RawProfileFeedItem[]>(
      "GET",
      `/users/posts?${q.toString()}`,
    );
    return rows.map(normalizeProfileFeedItem);
  },
  /** プロフィール画面「フォロー中」タブの一覧取得（無限スクロール、#56）。 */
  following(
    actorId: string,
    params?: { limit?: number; until_id?: string; since_id?: string },
  ) {
    const q = cursorParams(params);
    q.set("actor_id", actorId);
    return request<FollowListItem[]>(
      "GET",
      `/users/following?${q.toString()}`,
    );
  },
  /** プロフィール画面「フォロワー」タブの一覧取得（無限スクロール、#56）。 */
  followers(
    actorId: string,
    params?: { limit?: number; until_id?: string; since_id?: string },
  ) {
    const q = cursorParams(params);
    q.set("actor_id", actorId);
    return request<FollowListItem[]>(
      "GET",
      `/users/followers?${q.toString()}`,
    );
  },
  /** リモートFediアクターのフォロー中/フォロワーをAP経由で全件取得する（#68）。
   * ローカルDBが把握している範囲を超えた「相手サーバー上の実際の全件」を返す。 */
  remoteFollowSummary(actorId: string, direction: "following" | "followers") {
    const q = new URLSearchParams({ actor_id: actorId, direction });
    return request<RemoteFollowSummaryResponse>(
      "GET",
      `/users/remote-follow-summary?${q.toString()}`,
    );
  },
  /** 変えた項目だけを差分で送る（別の画面の変更と重なったら `EDIT_CONFLICT`）。 */
  updateProfile(patch: {
    display_name?: Edit<string>;
    /** 別の画面の変更と行単位で 3-way マージされる。 */
    bio?: Edit<string>;
    avatar_media_id?: Edit<string | null>;
    banner_media_id?: Edit<string | null>;
    profile_fields?: Edit<ProfileField[]>;
    /** `YYYY-MM-DD`、`null`で削除。 */
    birthday?: Edit<string | null>;
    /** `true`ならFediverseへ`vcard:bday`として公開する（デフォルト`false`）。 */
    birthday_public?: Edit<boolean>;
  }) {
    return request<{
      username: string;
      display_name?: string;
      bio?: string;
      avatar_media_id?: number;
      banner_media_id?: number;
      profile_fields: ProfileField[];
      birthday?: string;
      birthday_public: boolean;
    }>("PATCH", "/users/profile", patch);
  },
};

/** プロフィールの「別のアカウント」（alsoKnownAs、seiran独自拡張）。 */
export const alsoKnownAs = {
  add(target: string) {
    return request<AlsoKnownAsItem[]>("POST", "/users/also-known-as", { target });
  },
  remove(actorId: string) {
    return request<AlsoKnownAsItem[]>(
      "DELETE",
      `/users/also-known-as/${encodeURIComponent(actorId)}`,
    );
  },
};

export const blocks = {
  create(target: string) {
    return request<{ status: string }>("POST", "/blocks/create", { target });
  },
  delete(target: string) {
    return request<{ status: string }>("POST", "/blocks/delete", { target });
  },
  /** 設定画面のブロック一覧（#55）。 */
  list() {
    return request<MutedOrBlockedActor[]>("GET", "/blocks");
  },
};

export const mutes = {
  create(target: string) {
    return request<{ status: string }>("POST", "/mutes/create", { target });
  },
  delete(target: string) {
    return request<{ status: string }>("POST", "/mutes/delete", { target });
  },
  /** 設定画面のミュート一覧（#55）。 */
  list() {
    return request<MutedOrBlockedActor[]>("GET", "/mutes");
  },
};

/** リポストミュート: 対象ユーザーの通常投稿は表示したまま、リポストのみを
 * ホーム・ローカル・グローバルタイムラインから隠す独立フラグ。ミュート・ブロックとは別物。 */
export const repostMutes = {
  create(target: string) {
    return request<{ status: string }>("POST", "/repost-mutes/create", { target });
  },
  delete(target: string) {
    return request<{ status: string }>("POST", "/repost-mutes/delete", { target });
  },
  /** 設定画面のミュート・ブロック管理「リポストミュート」タブ一覧。 */
  list() {
    return request<MutedOrBlockedActor[]>("GET", "/repost-mutes");
  },
};

export const actors = {
  /** 検索画面「ユーザー」タブ。表示名・ハンドル・自己紹介で探す（Misskey 互換 `users/search` と同じ検索）。 */
  searchUsers(q: string, params: { limit?: number; offset?: number } = {}, signal?: AbortSignal) {
    const query = new URLSearchParams({ q });
    if (params.limit) query.set("limit", String(params.limit));
    if (params.offset) query.set("offset", String(params.offset));
    return request<ActorSuggestion[]>("GET", `/users/search?${query.toString()}`, undefined, signal);
  },
  /** DB上のアクターを表示名・ハンドルの部分一致で検索する（リスト・DM用）。 */
  search(q: string, limit = 10, signal?: AbortSignal) {
    const query = new URLSearchParams({ q, limit: String(limit) });
    return request<ActorSuggestion[]>(
      "GET",
      `/actors/search?${query.toString()}`,
      undefined,
      signal,
    );
  },
  /** ハンドルの前方一致で検索する（投稿欄の@サジェスト用、qに先頭@は含めない）。 */
  suggest(q: string, limit = 10, signal?: AbortSignal) {
    const query = new URLSearchParams({ q, limit: String(limit) });
    return request<ActorSuggestion[]>(
      "GET",
      `/actors/suggest?${query.toString()}`,
      undefined,
      signal,
    );
  },
};

/** ログイン後に見る、アカウント作成後でまだ完了していない DID 転入の取り込み状況
 * （`GET /api/account/migration`）。 */
export interface AccountMigration {
  status: string;
  records_imported: number;
  records_total: number;
  blobs_imported: number;
  blobs_given_up: number;
  blobs_total: number;
  /** PLC 提出後のリポジトリの取り直しが済んだか。 */
  repo_refetched: boolean;
  /** 転入元から取れずに取り直しを待っている。 */
  waiting_for_source: boolean;
  /** 利用者が取り込みを打ち切ったか。 */
  aborted: boolean;
}

export const account = {
  /** アカウント作成後でまだ完了していない DID 転入。無ければ null。 */
  migration() {
    return request<AccountMigration | null>("GET", "/account/migration");
  },
  /** DID 転入の取り込みを打ち切る（以後、転入元からは何も取らない。再開はできない）。 */
  abortMigrationImport() {
    return request<{ status: string }>("POST", "/account/migration/abort-import");
  },
  withdraw(confirmHandle: string) {
    return request<void>("POST", "/account/withdraw", {
      confirm_handle: confirmHandle,
    });
  },
  /** 設定画面のアカウント設定からパスワードを変更する（#55、要現パスワード確認）。 */
  changePassword(currentPassword: string, newPassword: string) {
    return request<void>("POST", "/account/change-password", {
      current_password: currentPassword,
      new_password: newPassword,
    });
  },
  /** 発行済みの全JWT（このリクエスト自身も含む）を一括失効させる。成功後は
   * このセッションも無効になるため、呼び出し側でログアウト処理を行うこと。 */
  revokeAllSessions() {
    return request<void>("POST", "/account/revoke-all-sessions");
  },
  /** 設定画面「表示」から表示言語を変更する（#55、`null` で自動に戻す）。選ぶ前の値からの
   * 差分で、別の画面で変えられていたら `EDIT_CONFLICT`。 */
  updateLanguage(language: Edit<string | null>) {
    return request<void>("POST", "/account/language", { language });
  },
  /** ブラウザのタイムゾーン（IANA 名）を記録する。ログイン直後に送り、日付だけの検索条件を
   * Mastodon 互換 API 等でもその人の暦の日付として解釈できるようにする。 */
  updateTimeZone(timeZone: string) {
    return request<void>("POST", "/account/time-zone", { time_zone: timeZone });
  },
  /** 設定画面「表示」からワンタッチリアクションバーの表示を切り替える。 */
  updateQuickReactions(show: boolean) {
    return request<void>("POST", "/account/quick-reactions", { show });
  },
  /** 設定画面「表示」から絵文字リアクションを使うかを切り替える。 */
  updateEmojiReactions(enabled: boolean) {
    return request<void>("POST", "/account/emoji-reactions", { enabled });
  },
  /** 設定画面「プライバシー」の現在値を取得する。Bsky Discoverフィード等からの除外要求。 */
  getContentVisibility() {
    return request<{ hide_from_algorithmic_recommendations: boolean }>(
      "GET",
      "/account/content-visibility",
    );
  },
  /** 設定画面「プライバシー」から、Bsky Discoverフィード等のアルゴリズムレコメンドから
   * 除外するよう要求するかどうかを更新する。 */
  updateContentVisibility(hideFromAlgorithmicRecommendations: boolean) {
    return request<{ hide_from_algorithmic_recommendations: boolean }>(
      "POST",
      "/account/content-visibility",
      { hide_from_algorithmic_recommendations: hideFromAlgorithmicRecommendations },
    );
  },
  /** 設定画面「プライバシー」の Bluesky 向け設定（ATP の self レコードで表すもの）を取得する。 */
  getBlueskyPrivacy() {
    return request<BlueskyPrivacy>("GET", "/account/bluesky-privacy");
  },
  /** 設定画面「プライバシー」の Bluesky 向け設定を、指定した項目だけ更新する。ラジオボタンの
   * `allow_activity_subscriptions` は選ぶ前の値からの差分（別の画面で変えられていたら
   * `EDIT_CONFLICT`）、スイッチの `hide_from_unauthenticated` は値だけ。 */
  updateBlueskyPrivacy(update: {
    hide_from_unauthenticated?: boolean;
    allow_activity_subscriptions?: Edit<BlueskyPrivacy["allow_activity_subscriptions"]>;
  }) {
    return request<BlueskyPrivacy>("POST", "/account/bluesky-privacy", update);
  },
  /** 設定画面「プライバシー」の承認制フォロー（鍵アカウント）の現在値を取得する。
   * Mastodon/Misskey準拠の`manuallyApprovesFollowers`で、投稿の公開範囲には影響しない。 */
  getLock() {
    return request<FollowApprovalResponse>("GET", "/account/lock");
  },
  /** 設定画面「プライバシー」の承認制フォローの設定を、指定した項目だけ更新する。
   * `is_locked` をOFFにした場合、その時点で存在した承認待ちフォローリクエストはサーバー側で
   * 一括承認される。 */
  updateLock(update: Partial<FollowApprovalSettings>) {
    return request<FollowApprovalResponse>("POST", "/account/lock", update);
  },
  /** ガイド（確認ダイアログ等）の非表示状態を切り替える。更新後の非表示ガイド一覧を返す。 */
  updateHiddenGuide(guide: string, hidden: boolean) {
    return request<{ hidden_guides: string[] }>("POST", "/account/hidden-guides", {
      guide,
      hidden,
    });
  },
  /** 設定画面のアカウント設定からメールアドレス変更をリクエストする（#59、新アドレス宛に確認メール送信）。 */
  requestEmailChange(newEmail: string) {
    return request<void>("POST", "/account/email/request-change", {
      new_email: newEmail,
      language: mailLanguage(),
    });
  },
  /** 確認メールのリンク（`/verify-email-change?token=...`）を踏んだ際にトークンを確定する（#59）。 */
  confirmEmailChange(token: string) {
    return request<void>("POST", "/account/email/confirm-change", { token });
  },
  totp: {
    /** 設定画面「二段階認証」の現在の状態。 */
    status() {
      return request<TwoFactorStatus>("GET", "/account/totp/status");
    },
    /** メールによる二段階認証の切り替え。無効にするときだけ現在のパスワードが要る。 */
    setEmail(enabled: boolean, currentPassword?: string) {
      return request<void>("POST", "/account/two-factor/email", {
        enabled,
        current_password: currentPassword,
      });
    },
    /** 「このデバイスを記憶する」で記憶したデバイスをすべて解除する。 */
    revokeTrustedDevices() {
      return request<void>("POST", "/account/two-factor/trusted-devices/revoke");
    },
    /** シークレットを新規生成する（未確定、`enable`で確認コード検証するまで有効にならない）。 */
    setup() {
      return request<{ secret: string; otpauth_url: string }>(
        "POST",
        "/account/totp/setup",
      );
    },
    /** 確認コードを検証して有効化する。成功時のみ表示するリカバリーコードを10件返す。 */
    enable(code: string) {
      return request<{ recovery_codes: string[] }>(
        "POST",
        "/account/totp/enable",
        { code },
      );
    },
    /** 現在のパスワード確認の上で無効化する。 */
    disable(currentPassword: string) {
      return request<void>("POST", "/account/totp/disable", {
        current_password: currentPassword,
      });
    },
  },
  google: {
    status() {
      return request<GoogleLinkStatus>("GET", "/account/google");
    },
    /** 紐付け用の Google 認可画面の URL を取得する（呼び出し側が遷移する）。 */
    start() {
      return request<{ url: string }>("POST", "/account/google/start");
    },
    unlink() {
      return request<void>("DELETE", "/account/google");
    },
  },
  passkeys: {
    list() {
      return request<PasskeySummary[]>("GET", "/account/passkeys");
    },
    async register(name: string) {
      const start = await request<WebAuthnEnvelope<RegistrationOptionsJson>>(
        "POST",
        "/account/passkeys/registration/start",
        { name },
      );
      const credential = (await navigator.credentials.create({
        publicKey: registrationOptions(start.public_key.publicKey),
      })) as PublicKeyCredential | null;
      if (!credential) throw new Error("Passkey registration was cancelled");
      return request<PasskeySummary>(
        "POST",
        "/account/passkeys/registration/finish",
        {
          token: start.token,
          credential: credentialJson(credential),
        },
      );
    },
    delete(id: string) {
      return request<void>(
        "DELETE",
        `/account/passkeys/${encodeURIComponent(id)}`,
      );
    },
  },
};

