import type { ComposerDraft } from "./composerDraft";

/** 共有リンク（`/share`）のクエリ。Misskey の共有フォームと同じ名前で受け取る。 */
export interface ShareParams {
  /** 投稿欄の初期内容。リンクが指定しなかった項目は持たない。 */
  content: Partial<ComposerDraft>;
  /** 返信先・引用元。`id` はこのサーバーのポスト ID、`uri` はリモートのポストの URL。 */
  reply: ShareReference | null;
  quote: ShareReference | null;
}

export type ShareReference = { id: string } | { uri: string };

function shareText(params: URLSearchParams): string {
  const title = params.get("title");
  const text = params.get("text");
  const url = params.get("url");
  let result = "";
  if (title) result += `[ ${title} ]\n`;
  if (title && text?.startsWith(title)) {
    // 本文の先頭に題名を重ねて渡すアプリがあるので、二重に入れない。
    result += `${text.slice(title.length).trimStart()}\n`;
  } else if (text) {
    result += `${text}\n`;
  }
  if (url) {
    // 日本語などを含む URL は、エンコードした形でないと本文中で URL として途切れる。
    try {
      result += new URL(url).href;
    } catch {
      result += url;
    }
  }
  return result.trim();
}

function shareAudience(params: URLSearchParams): Partial<ComposerDraft> {
  const audience: Partial<ComposerDraft> = {};
  switch (params.get("visibility")) {
    case "public":
      audience.visibility = "public";
      break;
    case "home":
      audience.visibility = "unlisted";
      break;
    // `specified`（宛先指定）は投稿欄では作れない。無視すると、宛先を絞ったつもりのリンクが
    // パブリックを既定にして開くので、選べる中で最も狭い範囲にする。
    case "followers":
    case "specified":
      audience.visibility = "followers_only";
      // Bluesky へはフォロワー限定で配送できず、オンのままだとプライベートを選べない。
      audience.deliverBsky = false;
      break;
  }
  if (params.get("localOnly") === "1") {
    audience.deliverFedi = false;
    audience.deliverBsky = false;
  }
  return audience;
}

function reference(params: URLSearchParams, name: "reply" | "renote"): ShareReference | null {
  const id = params.get(`${name}Id`);
  if (id) return { id };
  const uri = params.get(`${name}Uri`);
  return uri ? { uri } : null;
}

export function parseShareParams(params: URLSearchParams): ShareParams {
  return {
    content: { text: shareText(params), ...shareAudience(params) },
    reply: reference(params, "reply"),
    quote: reference(params, "renote"),
  };
}
