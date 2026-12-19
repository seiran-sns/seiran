import { createContext, useContext, useEffect, useState } from "react";
import { api } from "../api/client";
import { setServerVersionHandler } from "../api/versionCompat";
import { configureInternalMediaOrigins, configureMediaProxy } from "../utils/mediaProxy";
import { useLowContrast } from "../stores/lowContrastStore";
import { useTheme } from "./ThemeContext";

/**
 * サイト外観メタ（名称・カラー・アイコン）を全体へ供給する（issue #30）。
 * `POST /api/meta` を起動時に取得し、`site_color` を CSS 変数へ反映する。
 */
interface SiteMeta {
  name: string;
  iconUrl: string;
  color: string;
  /** サーバーのバージョン（`GET /api/meta`の`version`、「このサーバーの詳細」ダイアログ表示用）。 */
  serverVersion: string;
  /** サイトタイトルの生HTML版（#243、ログイン画面のタイトル表示専用）。管理者専用入力のため
   * サニタイズせずそのまま描画する想定。 */
  titleHtml: string;
  /** サイト説明テキストの生HTML版（#243、ログイン画面専用）。 */
  descriptionHtml: string;
  /** 利用規約の生HTML版。空文字列なら登録画面は同意チェックボックス自体を表示しない
   * （`TermsOfServiceField`参照）。 */
  termsOfServiceHtml: string;
  loginBackgroundUrl: string;
  loginBackgroundType: "image" | "video" | "";
  /** ユーザー数上限に達していて新規登録・転入できない（登録・転入フォームが案内を出す）。 */
  accountLimitReached: boolean;
  /** 管理者が新規登録・転入の受付を停止している。 */
  registrationClosed: boolean;
  /** 管理者が Google 認証を設定している（ログイン・登録画面に Google ボタンを出す）。 */
  googleLoginEnabled: boolean;
  /** このサーバーのドメイン（`LocalDomain`）。ATP ハンドルの末尾（`@user.<domain>`）の表示に使う。 */
  localDomain: string;
}

const EMPTY_SITE_META: SiteMeta = {
  name: "seiran",
  iconUrl: "",
  color: "",
  serverVersion: "",
  titleHtml: "",
  descriptionHtml: "",
  termsOfServiceHtml: "",
  loginBackgroundUrl: "",
  loginBackgroundType: "",
  accountLimitReached: false,
  registrationClosed: false,
  googleLoginEnabled: false,
  localDomain: "",
};

const SiteMetaContext = createContext<SiteMeta>(EMPTY_SITE_META);

/** site_color から派生アクセント色を CSS 変数に適用する。インラインstyle（documentElement）は
 * `:root[data-theme="dark"]`より詳細度が高くダークモードの既定パレットを上書きしてしまうため、
 * `--accent-deep`系は現在の実効テーマに応じて混合先を変える（ライトは白、ダークは
 * `--bg-elev-2`）。white固定のままだと、ダークモードでも常に明るい薄色になり、同じくダーク
 * モードの`--text`（明るい色）と輝度がほぼ同化して見えなくなる。
 * `--accent`自体もダークモードではsite_colorをそのまま使わず、白寄りに60%混合して明るくする
 * （この混合率は、既定ダークパレットの`--accent: #60a5fa`と輝度がほぼ一致するよう選んだもの。
 * ライトモード用に選ばれがちなsite_colorをそのまま使うと、ダークモードの暗い背景の上で
 * 文字色として沈んで見づらくなるため）。`--accent-strong`はプライマリボタン等の背景色として
 * 使われることが大半（文字色としての使用箇所は無い）のため、`--accent`と同じ値にしてしまうと
 * ダークモードでボタン背景まで一緒に明るくなってしまう。`--accent-strong`は
 * site_colorそのまま・テーマ非依存の値を保つ。 */
function applyColor(siteColor: string, isDark: boolean, lowContrast: boolean) {
  const root = document.documentElement.style;
  // 低コントラストモードでは、サイトカラーも灰色へ寄せて彩度を落とす（index.css の低コントラスト
  // パレットと揃える。インラインで上書きするので CSS 側だけでは効かない）。
  const color =
    siteColor && lowContrast
      ? `color-mix(in oklab, ${siteColor} 60%, ${isDark ? "#8b9099" : "#8e918f"})`
      : siteColor;
  if (!color) {
    // 既定に戻す（インラインで上書きした分をクリア）
    ["--accent", "--accent-strong", "--accent-hover", "--accent-deep", "--accent-deep-hover"].forEach((v) =>
      root.removeProperty(v)
    );
    return;
  }
  const accentColor = isDark ? `color-mix(in srgb, ${color} ${lowContrast ? 70 : 60}%, white)` : color;
  root.setProperty("--accent", accentColor);
  root.setProperty("--accent-strong", color);
  root.setProperty("--accent-hover", `color-mix(in srgb, ${color} 82%, black)`);
  if (lowContrast) {
    // 選択中のトグル等の背景。背景側へ混ぜると暗くなってグレーアウトに見えるので、明るさは
    // ページ背景とほぼ同じ明るさに固定し、サイトカラーの色相だけを控えめに付ける。
    const [l, hoverL] = isDark ? ["0.34", "0.38"] : ["0.935", "0.91"];
    root.setProperty("--accent-deep", `oklch(from ${siteColor} ${l} 0.05 h)`);
    root.setProperty("--accent-deep-hover", `oklch(from ${siteColor} ${hoverL} 0.055 h)`);
    return;
  }
  const deepMixTarget = isDark ? "var(--bg-elev-2)" : "white";
  root.setProperty("--accent-deep", `color-mix(in srgb, ${color} 14%, ${deepMixTarget})`);
  root.setProperty("--accent-deep-hover", `color-mix(in srgb, ${color} 24%, ${deepMixTarget})`);
}

/** サイトアイコン（#42）を favicon (<link rel="icon">) に反映する。空なら既定へ戻す。 */
function applyFavicon(iconUrl: string) {
  let link = document.querySelector<HTMLLinkElement>('link[rel="icon"]');
  if (!link) {
    link = document.createElement("link");
    link.rel = "icon";
    document.head.appendChild(link);
  }
  link.href = iconUrl || "/favicon.ico";
}

export function SiteMetaProvider({ children }: { children: React.ReactNode }) {
  const { effectiveTheme } = useTheme();
  const lowContrast = useLowContrast();
  const [meta, setMeta] = useState<SiteMeta>(EMPTY_SITE_META);

  useEffect(() => {
    const controller = new AbortController();
    api
      .meta(controller.signal)
      .then((m) => {
        configureMediaProxy(m.mediaProxyUrl ?? "");
        configureInternalMediaOrigins(m.internalMediaOrigins ?? []);
        const next: SiteMeta = {
          name: m.name || "seiran",
          iconUrl: m.siteIconUrl ?? "",
          color: m.siteColor ?? "",
          serverVersion: m.version,
          titleHtml: m.siteTitleHtml || m.name || "seiran",
          descriptionHtml: m.siteDescriptionHtml ?? "",
          termsOfServiceHtml: m.termsOfServiceHtml ?? "",
          loginBackgroundUrl: m.loginBackgroundUrl ?? "",
          loginBackgroundType: m.loginBackgroundType ?? "",
          accountLimitReached: m.accountLimitReached ?? false,
          registrationClosed: m.registrationClosed ?? false,
          googleLoginEnabled: m.googleLoginEnabled ?? false,
          localDomain: (m.uri ?? "").replace(/^https?:\/\//, "").replace(/\/.*$/, ""),
        };
        setMeta(next);
        applyFavicon(next.iconUrl);
        if (next.name) document.title = next.name;
      })
      .catch(() => {});
    return () => controller.abort();
  }, []);

  // 初回取得後は、全APIレスポンスへ付与される`x-seiran-server-version`ヘッダー
  // （`api/versionCompat.ts`の互換性チェックと共有）経由でサーバーバージョン表示を
  // 常時最新化する。デプロイし直しでサーバーが新バージョンになった場合、ページを
  // リロードしなくても次のAPIレスポンスを受けた時点で表示が追随する。
  useEffect(() => {
    setServerVersionHandler((version) => {
      setMeta((prev) => (prev.serverVersion === version ? prev : { ...prev, serverVersion: version }));
    });
    return () => setServerVersionHandler(null);
  }, []);

  // テーマ切替（ライト⇄ダーク）時にも、その時点の実効テーマで再計算して適用し直す。
  useEffect(() => {
    applyColor(meta.color, effectiveTheme === "dark", lowContrast);
  }, [meta.color, effectiveTheme, lowContrast]);

  return <SiteMetaContext.Provider value={meta}>{children}</SiteMetaContext.Provider>;
}

export function useSiteMeta() {
  return useContext(SiteMetaContext);
}
