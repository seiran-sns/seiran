import { Note, UserProfile } from "../api/client";
import i18n from "../i18n";
import seiranSkyline from "../assets/seiran-skyline.svg";

/** ISO 文字列を現在の表示言語の短い日時表記に変換する。今年の日時は年を省き、
 * 今年でない日時（過去の年・時計のずれで来年になったもの）は年も出す（年なしだと
 * 去年の同じ月日と区別できない）。年の境目は閲覧者のローカル時刻で判定する。 */
export function formatDate(iso: string, now: Date = new Date()): string {
  const date = new Date(iso);
  return date.toLocaleString(i18n.language, {
    ...(date.getFullYear() !== now.getFullYear() && { year: "numeric" }),
    month: "numeric",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

/** 返信数・引用数・リポスト数・リアクション数などの件数表示。1000未満はそのまま、
 * 1000以上は K（小数点以下1桁まで）、100万以降は M 表示にし、常に3桁以下に収める。 */
export function formatCount(n: number): string {
  if (n < 1000) return String(n);
  const isMillion = n >= 1_000_000;
  const divisor = isMillion ? 1_000_000 : 1000;
  const suffix = isMillion ? "M" : "K";
  const value = n / divisor;
  const intPart = Math.floor(value);
  if (intPart < 10) {
    const truncated = Math.floor(value * 10) / 10;
    return `${truncated.toFixed(1)}${suffix}`;
  }
  return `${intPart}${suffix}`;
}

/** ユーザーの acct 文字列（`@user` または `@user@domain`）。ローカルユーザーと、ハンドル自体が
 * ドメイン形式の Bsky ユーザー（domain が空）は domain を省略する。 */
export function userAcct(username: string, domain?: string | null): string {
  return domain && domain !== window.location.hostname ? `@${username}@${domain}` : `@${username}`;
}

/** どのサーバーで見ても通じる ID 文字列（ローカルユーザーにもドメインを付ける）。domain が無いものは、
 * ハンドル自体がドメイン形式の Bsky ユーザーならハンドルだけ、それ以外はローカルユーザーとみなす
 * （ローカルのユーザー名は `.` を含まない）。空文字列の domain は「ドメイン不明のリモート」なので補わない。 */
export function fullAcct(username: string, domain?: string | null): string {
  if (domain) return `@${username}@${domain}`;
  if (domain === "" || username.includes(".")) return `@${username}`;
  return `@${username}@${window.location.hostname}`;
}

/** ノート投稿者の acct 文字列（`userAcct`）。 */
export function acct(note: Note): string {
  return userAcct(note.user.username, note.user.domain);
}

/** プロフィール遷移用のクエリ文字列を組み立てる（ローカルは domain を省略）。 */
export function profileQuery(username: string, domain?: string): string {
  return domain && domain !== window.location.hostname
    ? `${username}@${domain}`
    : username;
}

/** プロフィールの permalink パス（Misskey 互換の `/@handle` 形式・#36）。 */
export function profilePath(username: string, domain?: string): string {
  return `/@${profileQuery(username, domain)}`;
}

/** リモートユーザーを元サーバー（Fedi）/ bsky.app（Bsky）上で開くための URL。ローカルなら null。 */
export function remoteProfileUrl(profile: UserProfile): string | null {
  if (profile.actor_type === "local") return null;
  if (profile.ap_uri) return profile.ap_uri;
  if (profile.at_did) return `https://bsky.app/profile/${profile.at_did}`;
  return null;
}

/** themeColor未宣言・Bsky共通の汎用デフォルト（薄いグレー）。バックエンドの
 * `remote_instance_info_resolve::DEFAULT_THEME_COLOR` と揃えている。 */
export const REMOTE_SERVER_BADGE_FALLBACK_COLOR = "#e4e4e7";

/** リモートサーバー表示（#NoteCardリモートサーバー表示）の元データ。NoteCardの
 * `note.user`、プロフィール画面の `profile` のどちらからも同じ形に正規化して渡す。 */
export interface RemoteServerSubject {
  actorType: string;
  domain?: string;
  instance?: { name?: string; themeColor?: string; iconUrl?: string };
}

/** リモートサーバー表示のバッジ情報（アイコン種別・ラベル・背景色）を計算する。
 * 実際のアイコン描画（Blueskyロゴ/instanceアイコン画像）は呼び出し側に委ねる
 * （NoteCardは横並びの小バッジ、プロフィール画面はIDの下のブロックと見た目が異なるため）。
 * Bskyは固定表示、Fediおよびremote_seiranはバックエンドが解決したインスタンス情報（`instance`）を使う。
 * ローカル（local）では表示しない。 */
export function remoteServerBadgeInfo(
  subject: RemoteServerSubject,
): { useBlueskyLogo: boolean; iconUrl?: string; label: string; bg: string } | null {
  if (subject.actorType === "bsky") {
    return { useBlueskyLogo: true, label: "Bluesky", bg: REMOTE_SERVER_BADGE_FALLBACK_COLOR };
  }
  if (subject.actorType === "fedi" || subject.actorType === "remote_seiran") {
    // バックエンドはfaviconの実在確認まで済ませてからiconUrlを返すため、ここでは
    // 有無だけで判定すればよい。取得できなかった場合はアイコン無し（🌐等への
    // フォールバックはしない）。
    return {
      useBlueskyLogo: false,
      iconUrl: subject.instance?.iconUrl,
      label: subject.instance?.name || subject.domain || "",
      bg: subject.instance?.themeColor || REMOTE_SERVER_BADGE_FALLBACK_COLOR,
    };
  }
  return null;
}

/** アクター種別に対応するプロトコルバッジ（絵文字 + ラベル）。`remote_seiran`はUnicode絵文字ではなく
 * 自前合成のアイコン（`iconUrl`、🌃の左半分+🏙️の右半分）を使うため、その場合`icon`はalt文字列に過ぎない。 */
export function protocolBadge(
  actorType: string,
): { icon: string; label: string; iconUrl?: string } | null {
  switch (actorType) {
    case "bsky":
      return { icon: "🦋", label: "Bluesky" };
    case "fedi":
      return { icon: "🌐", label: "Fediverse" };
    case "remote_seiran":
      return { icon: "seiran", label: "seiran", iconUrl: seiranSkyline };
    case "local":
      return null; // ローカルはバッジ不要
    default:
      return null;
  }
}

/** ローカル投稿の配送先バッジ。`protocol`はアイコン文字列ではなく配送先そのものを表す
 * 判別子で、描画側（NoteCard）がこれを見てアイコン（絵文字/SVGロゴ等）を選ぶ。
 * ローカル投稿以外は空。 */
export function deliveryBadges(
  note: Note,
): { protocol: "fedi" | "bsky"; label: string }[] {
  if (note.user.actorType !== "local") return [];
  const badges: { protocol: "fedi" | "bsky"; label: string }[] = [];
  if (note.deliverFedi) badges.push({ protocol: "fedi", label: i18n.t("home:badges.deliveredFedi") });
  if (note.deliverBsky) badges.push({ protocol: "bsky", label: i18n.t("home:badges.deliveredBsky") });
  return badges;
}

/** ポストの可視性バッジ（🔒️プライベート/🤫ひかえめ）。public/directはアイコン無し。
 * ローカル投稿・Fedi受信投稿の両方に対応（ローカルは投稿作成時の選択、Fedi受信はto/ccから判定）。 */
export function visibilityBadge(note: Note): { icon: string; label: string } | null {
  switch (note.visibility) {
    case "followers_only":
      return { icon: "🔒️", label: i18n.t("home:badges.visibilityPrivate") };
    case "unlisted":
      return { icon: "🤫", label: i18n.t("home:badges.visibilityUnlisted") };
    default:
      return null;
  }
}

const segmenter = new Intl.Segmenter();

export function countGraphemes(text: string): number {
  return [...segmenter.segment(text)].length;
}

export function countUtf8Bytes(text: string): number {
  return new TextEncoder().encode(text).length;
}

/** Bsky 配信時は 300grapheme/3,000B、それ以外は 3,000grapheme/10,000B の残数を返す。 */
export function calcRemaining(text: string, deliverBsky: boolean): number {
  const maxBytes = deliverBsky ? 3_000 : 10_000;
  const maxGraphemes = deliverBsky ? 300 : 3_000;
  const graphemes = countGraphemes(text);
  const bytes = countUtf8Bytes(text);
  return Math.min(maxGraphemes - graphemes, Math.floor((maxBytes - bytes) / 3));
}

/**
 * 書記素数とUTF-8バイト数の両方の上限に対する残数と、超過しているかを返す。
 * 残数は `calcRemaining` と同じく、バイト側は1文字3バイトとみなして書記素数に換算する。
 */
export function calcLimit(
  text: string,
  maxGraphemes: number,
  maxBytes: number,
): { remaining: number; over: boolean } {
  const graphemes = countGraphemes(text);
  const bytes = countUtf8Bytes(text);
  return {
    remaining: Math.min(maxGraphemes - graphemes, Math.floor((maxBytes - bytes) / 3)),
    over: graphemes > maxGraphemes || bytes > maxBytes,
  };
}

const BODY_URL_RE = /https?:\/\/[^\s<>()[\]]+/g;

/**
 * 本文中の生URLを出現順に検出し、重複を除いて返す（上限5件）。バックエンドの
 * `seiran_common::net::extract_body_urls` と同じルール・上限で、Bsky embed選択（#227）の
 * 投稿フォーム側候補一覧の算出に使う。
 */
export function extractBodyUrls(text: string): string[] {
  const seen = new Set<string>();
  const result: string[] = [];
  for (const match of text.matchAll(BODY_URL_RE)) {
    const url = match[0];
    if (seen.has(url)) continue;
    seen.add(url);
    result.push(url);
    if (result.length >= 5) break;
  }
  return result;
}

export type PollRemaining =
  | { tier: "seconds"; seconds: number }
  | { tier: "minutes"; minutes: number }
  | { tier: "hours"; hours: number; minutes: number }
  | { tier: "days"; days: number; hours: number; minutes: number };

/**
 * アンケート期限（`poll.endTime`、ISO8601）までの残り時間を算出する（#228）。粒度は
 * 残り時間に応じて自動選択する: 1分未満は秒単位、1分以上1時間未満は
 * 分単位、1時間以上1日未満は「時間+分」、1日以上は「日+時間+分」（いずれも切り捨て）。
 * 期限切れ・不正な日時なら`null`（呼び出し側は非表示にする）。`nowMs`を外から渡すことで、
 * 1秒ごとに更新される共有タイマー（`stores/secondTicker`）と組み合わせてライブ
 * カウントダウンにできる。
 */
export function pollRemainingTime(endTimeIso: string, nowMs: number): PollRemaining | null {
  const remainingMs = new Date(endTimeIso).getTime() - nowMs;
  if (!Number.isFinite(remainingMs) || remainingMs <= 0) return null;
  const totalSeconds = Math.floor(remainingMs / 1000);
  if (totalSeconds < 60) {
    return { tier: "seconds", seconds: totalSeconds };
  }
  const totalMinutes = Math.floor(totalSeconds / 60);
  if (totalMinutes < 60) {
    return { tier: "minutes", minutes: totalMinutes };
  }
  const totalHours = Math.floor(totalMinutes / 60);
  const minutes = totalMinutes % 60;
  if (totalHours < 24) {
    return { tier: "hours", hours: totalHours, minutes };
  }
  return { tier: "days", days: Math.floor(totalHours / 24), hours: totalHours % 24, minutes };
}
