import { cursorParams, request } from "./core";
import type { BskyEmbedChoice, CreateNoteBody, FrequentReaction, Note, NotificationItem, PollCreateInput, RawNote, ReactResult, ReactionActor, RepostEntry } from "./types";
import { normalizeNote } from "./types";

/** `api.notes.create` の引数から投稿 API の本文を組み立てる（予約投稿も同じ本文を送る）。 */

/** 投稿検索の条件（検索語とは別に指定する。すべて任意で、指定したものは AND）。 */
export interface PostSearchConditions {
  /** この時刻以降に作られた投稿（RFC 3339）。 */
  since?: string;
  /** この時刻より前に作られた投稿（RFC 3339）。 */
  until?: string;
  /** 投稿者の指定（`@user@host`・ローカルのユーザー名・Bluesky のハンドル・DID）。サーバーが解決する。 */
  user?: string;
  /** 投稿者のサーバー。`local`・`fediverse`（Fedi 全体）・`bluesky`（Bluesky 全体）・ホスト名。 */
  server?: string;
  /** ハッシュタグ（先頭 `#` なし）。 */
  tag?: string;
}
export function createNoteBody(
  text: string,
  deliverToFedi: boolean = true,
  deliverToBsky: boolean = true,
  attachmentIds: string[] = [],
  replyToId?: string,
  renoteId?: string,
  visibility?: "public" | "unlisted" | "followers_only" | "direct",
  recipientActorIds?: string[],
  quoteOfId?: string,
  bskyEmbedChoice?: BskyEmbedChoice,
  poll?: PollCreateInput,
  contentWarning?: string,
  linkCardUrls?: string[],
  language?: string,
  sensitiveAttachmentIds: string[] = [],
): CreateNoteBody {
  return {
    text,
    deliver_to_fedi: deliverToFedi,
    deliver_to_bsky: deliverToBsky,
    attachment_ids: attachmentIds.length > 0 ? attachmentIds : undefined,
    // 空でも送る（省略するとドライブ側の指定が使われる。Misskey 互換クライアント向け）。
    sensitive_attachment_ids: sensitiveAttachmentIds,
    reply_to_id: replyToId,
    renote_id: renoteId,
    quote_of_id: quoteOfId,
    visibility,
    recipient_actor_ids: recipientActorIds,
    bsky_embed_choice: bskyEmbedChoice,
    poll: poll && {
      choices: poll.choices,
      multiple: poll.multiple,
      expiresAtIso: poll.expiresAtIso,
      expiresInSeconds: poll.expiresInSeconds,
    },
    content_warning: contentWarning,
    link_card_urls: linkCardUrls && linkCardUrls.length > 0 ? linkCardUrls : undefined,
    language,
  };
}

export const notes = {
  async get(id: string) {
    return normalizeNote(
      await request<RawNote>("GET", `/notes/${encodeURIComponent(id)}`),
    );
  },
  async create(
    text: string,
    deliverToFedi: boolean = true,
    deliverToBsky: boolean = true,
    attachmentIds: string[] = [],
    replyToId?: string,
    renoteId?: string,
    visibility?: "public" | "unlisted" | "followers_only" | "direct",
    recipientActorIds?: string[],
    quoteOfId?: string,
    bskyEmbedChoice?: BskyEmbedChoice,
    poll?: PollCreateInput,
    contentWarning?: string,
    linkCardUrls?: string[],
    language?: string,
    sensitiveAttachmentIds: string[] = [],
  ) {
    return normalizeNote(
      await request<RawNote>(
        "POST",
        "/notes/create",
        createNoteBody(
          text,
          deliverToFedi,
          deliverToBsky,
          attachmentIds,
          replyToId,
          renoteId,
          visibility,
          recipientActorIds,
          quoteOfId,
          bskyEmbedChoice,
          poll,
          contentWarning,
          linkCardUrls,
          language,
          sensitiveAttachmentIds,
        ),
      ),
    );
  },
  async localTimeline(params?: {
    limit?: number;
    until_id?: string;
    since_id?: string;
    exclude_direct?: boolean;
    /** 管理者のモデレーション表示（ひかえめ・プライベートも含める。管理者以外は403）。 */
    moderation?: boolean;
  }) {
    const q = cursorParams(params);
    if (params?.exclude_direct) q.set("exclude_direct", "true");
    if (params?.moderation) q.set("moderation", "true");
    const qs = q.toString();
    const rows = await request<RawNote[]>(
      "GET",
      `/notes/local-timeline${qs ? `?${qs}` : ""}`,
    );
    return rows.map(normalizeNote);
  },
  async homeTimeline(params?: {
    limit?: number;
    until_id?: string;
    since_id?: string;
    exclude_direct?: boolean;
  }) {
    const q = cursorParams(params);
    if (params?.exclude_direct) q.set("exclude_direct", "true");
    const qs = q.toString();
    const rows = await request<RawNote[]>(
      "GET",
      `/notes/home-timeline${qs ? `?${qs}` : ""}`,
    );
    return rows.map(normalizeNote);
  },
  /** ソーシャルタイムライン（自分 + フォロー中 + ローカル全体、#78）。 */
  async socialTimeline(params?: {
    limit?: number;
    until_id?: string;
    since_id?: string;
    exclude_direct?: boolean;
  }) {
    const q = cursorParams(params);
    if (params?.exclude_direct) q.set("exclude_direct", "true");
    const qs = q.toString();
    const rows = await request<RawNote[]>(
      "GET",
      `/notes/social-timeline${qs ? `?${qs}` : ""}`,
    );
    return rows.map(normalizeNote);
  },
  /** グローバルタイムライン（postsテーブルの全投稿、#78）。 */
  async globalTimeline(params?: {
    limit?: number;
    until_id?: string;
    since_id?: string;
    exclude_direct?: boolean;
  }) {
    const q = cursorParams(params);
    if (params?.exclude_direct) q.set("exclude_direct", "true");
    const qs = q.toString();
    const rows = await request<RawNote[]>(
      "GET",
      `/notes/global-timeline${qs ? `?${qs}` : ""}`,
    );
    return rows.map(normalizeNote);
  },
  /** 前後のポスト（#226、最大5件＋読み込みボタン）。`beforeId`/`afterId`を渡すと
   * そのIDを起点に続きを取得する（省略時は対象ポスト自身が起点＝初回読み込み）。
   * `beforeLimit`/`afterLimit`を0にするとその方向は取得しない（片方向のみの読み込みボタン用）。 */
  async context(
    id: string,
    opts?: { beforeId?: string; afterId?: string; beforeLimit?: number; afterLimit?: number },
  ): Promise<{ before: Note[]; after: Note[] }> {
    const q = new URLSearchParams();
    if (opts?.beforeId) q.set("before_id", opts.beforeId);
    if (opts?.afterId) q.set("after_id", opts.afterId);
    if (opts?.beforeLimit !== undefined) q.set("before_limit", String(opts.beforeLimit));
    if (opts?.afterLimit !== undefined) q.set("after_limit", String(opts.afterLimit));
    const qs = q.toString();
    const raw = await request<{ before: RawNote[]; after: RawNote[] }>(
      "GET",
      `/notes/${encodeURIComponent(id)}/context${qs ? `?${qs}` : ""}`,
    );
    return {
      before: raw.before.map(normalizeNote),
      after: raw.after.map(normalizeNote),
    };
  },
  /** 対象ノートへの直系リプライ・引用の再帰取得（#226 返信タブ）。フラット配列で返る。 */
  async replies(id: string): Promise<Note[]> {
    const raw = await request<{ notes: RawNote[] }>(
      "GET",
      `/notes/${encodeURIComponent(id)}/replies`,
    );
    return raw.notes.map(normalizeNote);
  },
  /** 編集の元にする本文（表示用の`text`はメンションを書き換えていることがある）。編集できない投稿では失敗する。 */
  async editSource(id: string): Promise<string> {
    return (await request<{ text: string }>("GET", `/notes/${encodeURIComponent(id)}/edit`)).text;
  },
  /** 自分の投稿の本文を編集する（投稿から5分以内・1回だけ）。 */
  async edit(id: string, text: string): Promise<Note> {
    return normalizeNote(
      await request<RawNote>("PATCH", `/notes/${encodeURIComponent(id)}`, { text }),
    );
  },
  /** 編集履歴。新しい順で、先頭は現在の内容。 */
  async versions(id: string): Promise<Note[]> {
    const raw = await request<{ versions: RawNote[] }>(
      "GET",
      `/notes/${encodeURIComponent(id)}/versions`,
    );
    return raw.versions.map(normalizeNote);
  },
  /** 対象ノートへのリポスト一覧（#226 リポストタブ）。取り消し済みも履歴として含む。 */
  async reposts(id: string): Promise<RepostEntry[]> {
    return (
      await request<{ reposts: RepostEntry[] }>(
        "GET",
        `/notes/${encodeURIComponent(id)}/reposts`,
      )
    ).reposts;
  },
  deleteRepost(noteId: string) {
    return request<{ ok: boolean }>(
      "DELETE",
      `/notes/${encodeURIComponent(noteId)}/repost`,
    );
  },
  delete(noteId: string) {
    return request<{ ok: boolean }>(
      "DELETE",
      `/notes/${encodeURIComponent(noteId)}`,
    );
  },
  react(noteId: string, content: string) {
    return request<ReactResult>(
      "POST",
      `/notes/${encodeURIComponent(noteId)}/reactions`,
      { content },
    );
  },
  unreact(noteId: string, content: string) {
    return request<ReactResult>(
      "DELETE",
      `/notes/${encodeURIComponent(noteId)}/reactions/${encodeURIComponent(content)}`,
    );
  },
  reactionActors(noteId: string, content: string) {
    return request<{ actors: ReactionActor[] }>(
      "GET",
      `/notes/${encodeURIComponent(noteId)}/reactions/${encodeURIComponent(content)}/actors`,
    );
  },
  votePoll(noteId: string, optionIndexes: number[]) {
    return request<{
      ok: boolean;
      poll: NonNullable<Note["poll"]>;
      voted: boolean;
    }>("POST", `/notes/${encodeURIComponent(noteId)}/poll-vote`, {
      optionIndexes,
    });
  },
  pin(noteId: string) {
    return request<{ ok: boolean; pinnedPostIds: string[] }>(
      "POST",
      `/notes/${encodeURIComponent(noteId)}/pin`,
    );
  },
  unpin(noteId: string) {
    return request<{ ok: boolean; pinnedPostIds: string[] }>(
      "DELETE",
      `/notes/${encodeURIComponent(noteId)}/pin`,
    );
  },
  /** pendingなリプライ/引用/リポスト参照をその場で取り込む（#233/#234）。 */
  resolveReference(noteId: string, kind: "reply" | "quote" | "repost") {
    return request<{ status: "resolved" | "pending" | "gone" | "none"; postId: string | null }>(
      "POST",
      `/notes/${encodeURIComponent(noteId)}/resolve-reference`,
      { kind },
    );
  },
  async search(
    params: {
      q: string;
      limit?: number;
      session_id?: string;
      until_id?: string;
      since_id?: string;
    } & PostSearchConditions,
    signal?: AbortSignal,
  ) {
    const qs = new URLSearchParams();
    qs.set("q", params.q);
    if (params.since) qs.set("since", params.since);
    if (params.until) qs.set("until", params.until);
    if (params.user) qs.set("user", params.user);
    if (params.server) qs.set("server", params.server);
    if (params.tag) qs.set("tag", params.tag);
    if (params.limit) qs.set("limit", String(params.limit));
    if (params.session_id) qs.set("session_id", params.session_id);
    if (params.until_id) qs.set("until_id", params.until_id);
    if (params.since_id) qs.set("since_id", params.since_id);
    const raw = await request<{ notes: RawNote[]; session_id?: string }>(
      "GET",
      `/notes/search?${qs.toString()}`,
      undefined,
      signal,
    );
    return {
      notes: raw.notes.map(normalizeNote),
      session_id: raw.session_id,
    };
  },
};

/** Misskey API 互換の `/api/i/notifications`（Doc3 §5.5）。 */
export const notifications = {
  list(params?: {
    limit?: number;
    untilId?: string;
    sinceId?: string;
    markAsRead?: boolean;
    /** 通知種別（Misskey の種別名）で絞り込む。省略時は全種別。 */
    includeTypes?: string[];
    /** 通知の発生元ユーザーID（seiran 独自拡張）で絞り込む。`includeTypes` と AND。 */
    userIds?: string[];
  }) {
    return request<NotificationItem[]>("POST", "/i/notifications", {
      limit: params?.limit,
      untilId: params?.untilId,
      sinceId: params?.sinceId,
      markAsRead: params?.markAsRead,
      includeTypes: params?.includeTypes,
      userIds: params?.userIds,
      // 既定では返らない、対象ポストが削除済みの通知も一覧に出す（seiran 独自拡張）。
      includeNoteless: true,
    });
  },
  /** 未読通知の件数（100件で頭打ち）。メニュー「通知」と🔔のバッジ用。 */
  unreadCount() {
    return request<{ count: number }>("GET", "/notifications/unread-count");
  },
};

export const reactions = {
  /** 自分がよく使う絵文字を返す（絵文字ピッカーの「よく使う」タブ・クイックリアクション用）。
   * `utcOffsetMinutes` を渡すと今の時間帯によく使う絵文字を先に並べる（`lib/reactionTimeSlot.ts`）。 */
  frequent(utcOffsetMinutes?: number) {
    const query = utcOffsetMinutes === undefined ? "" : `?utcOffset=${utcOffsetMinutes}`;
    return request<{ items: FrequentReaction[] }>(
      "GET",
      `/reactions/frequent${query}`,
    );
  },
};
