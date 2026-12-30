/**
 * 本文中のリッチテキスト要素（Markdownリンク・生URL・メンション・絵文字ショートコード）を
 * 検出するための正規表現ソース文字列。`EmojiText`/`RichText` の両方から使われる。
 */

/** 絵文字ショートコード（`:name:`）。 */
export const SHORTCODE_SOURCE = ":[a-zA-Z0-9_+-]+:";

/** 英数字・アンダースコア（ショートコードの構成文字と同じ集合）。右端の接触判定に使う。 */
export const WORD_CHAR_RE = /[a-zA-Z0-9_]/;

/**
 * Markdownリンク `[text](url)`。内部リンクは `/` 始まり（`//`＝プロトコル相対URLは除外し
 * 外部リンク扱いにする）、外部リンクは `http(s)://` 始まりのみを許可する。
 */
const MARKDOWN_LINK_SOURCE = String.raw`\[(?<linkText>[^\]\n]+)\]\((?<linkUrl>https?://[^\s()]+|/(?!/)[^\s()]*)\)`;

const MARKDOWN_LINK_RE = new RegExp(MARKDOWN_LINK_SOURCE, "g");

/**
 * Markdownリンク `[text](url)` を表示テキストだけにする。リンクを置けない1行の抜粋
 * （メッセージ一覧の最新メッセージ等）で、記号がそのまま見えるのを防ぐ。
 */
export function stripLinkMarkers(text: string): string {
  return text.replace(MARKDOWN_LINK_RE, "$<linkText>");
}

/** 生URL（`[text](url)` の外側で本文に直接書かれた URL）の自動リンク化。 */
const URL_SOURCE = String.raw`(?<url>https?://[^\s<>()\[\]]+)`;

/**
 * `@user` / `@user@host`（Fediverse形式）/ `@handle.bsky.social`（Bskyハンドル形式）。
 * 直前が英数字・アンダースコアの場合はメールアドレスの一部とみなしマッチしない。
 */
export const MENTION_SOURCE = String.raw`(?<![\w])@(?<mention>[A-Za-z0-9_-]+(?:\.[A-Za-z0-9-]+)*(?:@[A-Za-z0-9.-]+)?)`;

/**
 * `#タグ`。直前が英数字・アンダースコア・`/` の場合はマッチしない（URLフラグメント
 * `page#section` の誤検出を防ぐ）。タグ本体にアルファベットを1文字も含まないもの
 * （`#2026` 等の純数字列）は誤検出防止のため対象外（バックエンドの抽出ルールと同じ、
 * `crates/seiran-common/src/hashtag.rs` 参照）。
 */
const HASHTAG_SOURCE = String.raw`(?<![\w/])#(?<hashtag>[\p{L}\p{N}_]*\p{L}[\p{L}\p{N}_]*)`;

/** 本文中のリッチテキスト要素をまとめて検出する結合正規表現（`RichText` 用）。 */
export const RICH_TEXT_SOURCE = [
  MARKDOWN_LINK_SOURCE,
  URL_SOURCE,
  MENTION_SOURCE,
  HASHTAG_SOURCE,
  `(?<shortcode>${SHORTCODE_SOURCE})`,
].join("|");

/**
 * Markdownリンクのリンクテキストが `#タグ` 形状かどうかの判定専用の正規表現。
 * AP由来のハッシュタグアンカーは `[#foo](リモートのタグページURL)` という外部リンク
 * 形状で届くが、ハッシュタグはローカル・Fedi・Bsky出自を問わず同列に扱うため、
 * `RichText` はこの形状を検出した場合に外部リンクではなく内部タグリンクとして描画する。
 */
export const HASHTAG_LINK_TEXT_RE = new RegExp(`^${HASHTAG_SOURCE}$`, "u");
