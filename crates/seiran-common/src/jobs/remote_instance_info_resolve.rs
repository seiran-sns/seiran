//! リモートインスタンス（Fedi、`actors.domain`単位）のnodeinfoを取得し
//! `remote_instance_meta` へキャッシュする（#NoteCardリモートサーバー表示）。
//!
//! notes API / Misskey互換API がノート一覧を組み立てる際、キャッシュ未登録のドメインを
//! 見つけるとこのジョブを積む（`AppState::enqueue_remote_instance_info_resolve`）。
//! 取得できてもできなくても必ず1行キャッシュする（未対応サーバーへ毎回リトライしないため）。
//! `node_name`（サーバー名称）はnodeinfoの`metadata.nodeName`を優先し、未宣言なら
//! トップページの`<title>`タグへフォールバックする（両方無ければ読み出し側
//! `build_instance_info` がドメイン名で暫定表示する）。
//! `theme_color` はリモートの宣言値を優先し、未宣言なら既知フォーク固有色→汎用デフォルト
//! （薄いグレー）の順にフォールバックした「表示に使う最終値」を書き込む（フロントエンドは
//! この値をそのまま描画するだけでよい設計、Misskey API `UserLite.instance.themeColor` 上位互換）。

use std::sync::Arc;

use regex::Regex;
use serde::Deserialize;

use crate::net::{decode_html_body, fetch_validated_with_accept, FetchError};
use crate::queue::worker::JobContext;
use crate::repository::{PgRemoteInstanceMetaRepository, RemoteInstanceMetaRepository};

/// 未宣言・非対応サーバー共通の汎用デフォルト（薄いグレー）。
pub const DEFAULT_THEME_COLOR: &str = "#e4e4e7";

// `application/jrd+json`はconcrnt-ap-bridge等が`.well-known/nodeinfo`のdiscovery文書に
// 使う（webfingerのJRD形式と同じ扱い、`ap::webfinger`も同様に許容している）。
const ACCEPT_JSON: &[&str] = &[
    "application/json",
    "application/ld+json",
    "application/jrd+json",
];
const ACCEPT_HTML: &[&str] = &["text/html", "application/xhtml+xml"];
const ACCEPT_IMAGE: &[&str] = &["image/", "application/octet-stream"];

#[derive(Deserialize)]
struct NodeinfoDiscovery {
    links: Vec<NodeinfoLink>,
}

#[derive(Deserialize)]
struct NodeinfoLink {
    rel: String,
    href: String,
}

#[derive(Deserialize)]
struct NodeinfoDoc {
    #[serde(default)]
    software: Option<NodeinfoSoftware>,
    #[serde(default)]
    metadata: Option<NodeinfoMetadata>,
}

#[derive(Deserialize)]
struct NodeinfoSoftware {
    name: Option<String>,
}

#[derive(Deserialize)]
struct NodeinfoMetadata {
    #[serde(rename = "nodeName")]
    node_name: Option<String>,
    #[serde(rename = "themeColor")]
    theme_color: Option<String>,
}

/// 既知の後発フォーク: nodeinfo で `themeColor` を宣言しない実装でも、ブランドカラーが
/// 広く知られているものだけ代替色を当てる。
pub fn fallback_color_for_software(software_name: &str) -> Option<&'static str> {
    match software_name.to_ascii_lowercase().as_str() {
        "fedibird" => Some("#f4dced"),          // 薄い赤紫
        "kmyblue" => Some("#d9ecfa"),           // 薄いブルー
        "mitra" => Some("#e8d9a6"),             // 濃いめのクリーム色
        "akkoma" => Some("#ddd9f5"),            // 薄い青紫
        "littlefedi" => Some("#d4f5e4"),        // ミントグリーン
        "concrnt-ap-bridge" => Some("#1d9bf0"), // rgb(29, 155, 240)
        "hollo" => Some("#0073aa"),
        "my" => Some("#ff6b6b"),
        "pleroma" => Some("#ffab40"), // rgb(255, 171, 64)
        _ => None,
    }
}

/// `#rgb`/`#rrggbb` のみ許容する（不正値をそのままフロントへ渡してCSSを壊さないため）。
fn is_valid_hex_color(s: &str) -> bool {
    let Some(hex) = s.strip_prefix('#') else {
        return false;
    };
    (hex.len() == 3 || hex.len() == 6) && hex.chars().all(|c| c.is_ascii_hexdigit())
}

/// `<link rel="icon">`/`<link rel="shortcut icon">`のhref（属性順序は問わない）を抽出する。
fn extract_favicon_link(html: &str) -> Option<String> {
    let patterns = [
        r#"(?i)<link[^>]*?rel=["'](?:shortcut icon|icon)["'][^>]*?href=["']([^"']+)["']"#,
        r#"(?i)<link[^>]*?href=["']([^"']+)["'][^>]*?rel=["'](?:shortcut icon|icon)["']"#,
    ];
    for pattern in patterns {
        if let Ok(re) = Regex::new(pattern) {
            if let Some(cap) = re.captures(html) {
                let raw = cap.get(1)?.as_str();
                return Some(html_escape::decode_html_entities(raw).into_owned());
            }
        }
    }
    None
}

/// `<title>...</title>`の中身を抽出する（前後空白除去・HTMLエンティティデコード、空なら`None`）。
fn extract_title(html: &str) -> Option<String> {
    let re = Regex::new(r#"(?is)<title[^>]*>(.*?)</title>"#).ok()?;
    let raw = re.captures(html)?.get(1)?.as_str().trim();
    if raw.is_empty() {
        return None;
    }
    // `node_name` は VARCHAR(255)。DB列長を超える<title>で INSERT が失敗しないよう
    // 文字数（バイト数ではなく）で切り詰める。
    Some(
        html_escape::decode_html_entities(raw)
            .chars()
            .take(255)
            .collect(),
    )
}

/// Mastodon系に多い`<title>`の「{ドメイン} - {サイト名}」（逆順の「{サイト名} - {ドメイン}」も
/// 稀にある）という慣習に対応し、ドメイン部分だけ取り除く
/// （例: "fedibird.com - Fedibird" → "Fedibird"）。
/// `to_ascii_lowercase()`はASCIIのみを変換しバイト長を変えないため、
/// 比較用に小文字化した文字列上で見つけたバイト位置でそのまま元の`title`を安全にスライスできる。
fn strip_domain_from_title(title: &str, domain: &str) -> String {
    let title_lower = title.to_ascii_lowercase();
    let domain_lower = domain.to_ascii_lowercase();

    let prefix = format!("{domain_lower} - ");
    let stripped = if title_lower.starts_with(&prefix) {
        Some(title[prefix.len()..].trim())
    } else {
        let suffix = format!(" - {domain_lower}");
        if title_lower.ends_with(&suffix) {
            Some(title[..title.len() - suffix.len()].trim())
        } else {
            None
        }
    };
    // 剥がした結果が空（titleが"{ドメイン} - "だけだった等）なら元のtitleを使う。
    match stripped {
        Some(s) if !s.is_empty() => s.to_string(),
        _ => title.to_string(),
    }
}

/// トップページHTMLを1回だけ取得し、サーバーアイコンURLと`<title>`をまとめて解決する。
/// アイコンはまず`<link rel="icon">`をHTMLから探し、無ければ`/favicon.ico`を実際に
/// 取得できるか試す（存在しないURLをそのまま返すとフロントで壊れた画像になるため）。
/// `title`はnodeinfoが`metadata.nodeName`を宣言しないサーバー向けのサーバー名フォールバック
/// （`build_instance_info`のドメイン名フォールバックより優先）。
async fn fetch_homepage_meta(domain: &str) -> (Option<String>, Option<String>) {
    let home_url = format!("https://{domain}/");
    let mut icon_url = None;
    let mut title = None;
    if let Ok((bytes, content_type)) =
        fetch_validated_with_accept(&home_url, ACCEPT_HTML, "text/html").await
    {
        let html = decode_html_body(&bytes, &content_type);
        if let Some(href) = extract_favicon_link(&html) {
            if let Ok(resolved) = reqwest::Url::parse(&home_url).and_then(|base| base.join(&href)) {
                icon_url = Some(resolved.to_string());
            }
        }
        title = extract_title(&html).map(|t| strip_domain_from_title(&t, domain));
    }

    if icon_url.is_none() {
        let fallback = format!("https://{domain}/favicon.ico");
        if fetch_validated_with_accept(&fallback, ACCEPT_IMAGE, "image/*")
            .await
            .is_ok()
        {
            icon_url = Some(fallback);
        }
    }

    (icon_url, title)
}

fn pick_nodeinfo_link(links: &[NodeinfoLink]) -> Option<&str> {
    links
        .iter()
        .find(|l| l.rel.ends_with("schema/2.1"))
        .or_else(|| links.iter().find(|l| l.rel.ends_with("schema/2.0")))
        .or_else(|| links.iter().find(|l| l.rel.contains("nodeinfo")))
        .map(|l| l.href.as_str())
}

pub async fn handle(domain: String, ctx: Arc<JobContext>) -> Result<(), String> {
    let Some(pool) = &ctx.db_pool else {
        tracing::warn!(
            "[RemoteInstanceInfoResolve] DB pool 未設定のためスキップ (domain={})",
            domain
        );
        return Ok(());
    };
    let repo = PgRemoteInstanceMetaRepository::new(pool.clone());

    let result = fetch_nodeinfo(&domain).await;
    let (software_name, node_name, declared_theme_color) = match result {
        Ok(v) => v,
        Err(FetchError::FetchFailed | FetchError::UpstreamError | FetchError::DnsFailed) => {
            // 一時的な失敗の可能性があるためリトライさせる（キャッシュ行はまだ書かない）。
            return Err(format!("nodeinfo取得失敗（リトライ対象）: domain={domain}"));
        }
        Err(e) => {
            // nodeinfo未対応・不正レスポンス等は再試行しても無駄。汎用デフォルトで
            // 1行キャッシュし、以後このドメインへは二度と問い合わせない。
            tracing::info!(
                "[RemoteInstanceInfoResolve] 取得を諦めます domain={} reason={}",
                domain,
                e
            );
            (None, None, None)
        }
    };

    let theme_color = declared_theme_color
        .filter(|c| is_valid_hex_color(c))
        .or_else(|| {
            software_name
                .as_deref()
                .and_then(fallback_color_for_software)
                .map(str::to_string)
        })
        .unwrap_or_else(|| DEFAULT_THEME_COLOR.to_string());
    let (icon_url, homepage_title) = fetch_homepage_meta(&domain).await;
    // nodeinfoの metadata.nodeName を優先し、無ければ<title>タグへフォールバックする
    // （ドメイン名そのものへのフォールバックは読み出し側 build_instance_info が担う）。
    let node_name = node_name.or(homepage_title);

    repo.upsert(
        &domain,
        software_name.as_deref(),
        node_name.as_deref(),
        Some(&theme_color),
        icon_url.as_deref(),
    )
    .await
    .map_err(|e| format!("remote_instance_meta UPSERT失敗: {}", e))?;

    tracing::info!(
        "[RemoteInstanceInfoResolve] キャッシュ完了 domain={} software={:?}",
        domain,
        software_name
    );
    Ok(())
}

#[allow(clippy::type_complexity)]
async fn fetch_nodeinfo(
    domain: &str,
) -> Result<(Option<String>, Option<String>, Option<String>), FetchError> {
    let discovery_url = format!("https://{domain}/.well-known/nodeinfo");
    let (bytes, _) =
        fetch_validated_with_accept(&discovery_url, ACCEPT_JSON, "application/json").await?;
    let discovery: NodeinfoDiscovery =
        serde_json::from_slice(&bytes).map_err(|_| FetchError::UnsupportedType)?;
    let href = pick_nodeinfo_link(&discovery.links).ok_or(FetchError::UnsupportedType)?;

    let (doc_bytes, _) = fetch_validated_with_accept(href, ACCEPT_JSON, "application/json").await?;
    let doc: NodeinfoDoc =
        serde_json::from_slice(&doc_bytes).map_err(|_| FetchError::UnsupportedType)?;

    let software_name = doc.software.and_then(|s| s.name);
    let (node_name, theme_color) = match doc.metadata {
        Some(m) => (m.node_name, m.theme_color),
        None => (None, None),
    };
    Ok((software_name, node_name, theme_color))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_domain_prefix() {
        assert_eq!(
            strip_domain_from_title("fedibird.com - Fedibird", "fedibird.com"),
            "Fedibird"
        );
    }

    #[test]
    fn strips_domain_prefix_case_insensitively() {
        assert_eq!(
            strip_domain_from_title("Fedibird.COM - Fedibird", "fedibird.com"),
            "Fedibird"
        );
    }

    #[test]
    fn strips_domain_suffix() {
        assert_eq!(
            strip_domain_from_title("Fedibird - fedibird.com", "fedibird.com"),
            "Fedibird"
        );
    }

    #[test]
    fn keeps_title_unchanged_when_domain_not_present() {
        assert_eq!(
            strip_domain_from_title("Misskey.dev", "misskey.dev"),
            "Misskey.dev"
        );
    }

    #[test]
    fn keeps_original_title_when_stripped_result_would_be_empty() {
        assert_eq!(
            strip_domain_from_title("fedibird.com - ", "fedibird.com"),
            "fedibird.com - "
        );
    }

    #[test]
    fn handles_multibyte_title_without_panicking() {
        assert_eq!(
            strip_domain_from_title("misskey.dev - みすきー公式", "misskey.dev"),
            "みすきー公式"
        );
    }
}
