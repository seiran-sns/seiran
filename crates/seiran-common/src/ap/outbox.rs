//! ActivityPub Outbox フェッチ & 過去ログ取得モジュール
//!
//! リモートアクターの Outbox コレクションをページネーションしながらフェッチし、
//! 「過去30日間 / 最大300件」のキャップを適用して Note を返す。

use chrono::{DateTime, Duration, Utc};

use super::client::{ApClient, ApError};

/// 指定アクターの AP Outbox から過去ログを取得する。
///
/// Note オブジェクトの JSON をそのまま返す。通常の Create(Note) 受信経路
/// （`save_ap_note_core`）へそのまま渡し、`seiranPost`・添付・URLカード・引用/返信解決を
/// 共通処理させるため、一部のフィールドだけに絞らない（`save_fetched_notes`）。
pub async fn fetch_ap_history_raw(
    ap_client: &ApClient,
    actor_uri: &str,
    max_posts: usize,
    max_days: i64,
    signing_key: Option<(&str, &str)>,
) -> Result<Vec<serde_json::Value>, ApError> {
    fetch_ap_outbox_objects(ap_client, actor_uri, max_posts, max_days, signing_key).await
}

async fn fetch_ap_outbox_objects(
    ap_client: &ApClient,
    actor_uri: &str,
    max_posts: usize,
    max_days: i64,
    signing_key: Option<(&str, &str)>,
) -> Result<Vec<serde_json::Value>, ApError> {
    let actor = ap_client
        .fetch_actor_with_key(actor_uri, signing_key)
        .await?;
    let outbox_url = match actor.outbox {
        Some(url) => url,
        None => {
            tracing::warn!(
                "[ApOutbox] {} の outbox フィールドが存在しません（スキップ）",
                actor_uri
            );
            return Ok(vec![]);
        }
    };

    let since = Utc::now() - Duration::days(max_days);
    let mut notes: Vec<serde_json::Value> = Vec::new();

    // Outbox コレクション取得
    let collection: serde_json::Value =
        match ap_client.get_maybe_signed(&outbox_url, signing_key).await {
            Ok(r) if r.status().is_success() => match r.json().await {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!("[ApOutbox] Outbox JSONパース失敗: {}", e);
                    return Ok(vec![]);
                }
            },
            Ok(r) => {
                tracing::warn!(
                    "[ApOutbox] Outbox HTTP {} (非公開とみなしスキップ): {}",
                    r.status(),
                    outbox_url
                );
                return Ok(vec![]);
            }
            Err(e) => {
                tracing::error!("[ApOutbox] Outbox 取得失敗 (スキップ): {}", e);
                return Ok(vec![]);
            }
        };

    // orderedItems がコレクション直下にある（ページネーションなし）パターン
    if let Some(items) = collection.get("orderedItems").and_then(|v| v.as_array()) {
        collect_notes(items, &since, max_posts, &mut notes);
        return Ok(notes);
    }

    // ページネーションあり: first ページを処理
    let mut next_url: Option<String> = match collection.get("first") {
        Some(serde_json::Value::String(url)) => Some(url.clone()),
        Some(page_val @ serde_json::Value::Object(_)) => {
            let done = process_page(page_val, &since, max_posts, &mut notes);
            if done {
                return Ok(notes);
            }
            page_val
                .get("next")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        }
        _ => return Ok(notes),
    };

    // ページネーションループ
    while let Some(url) = next_url {
        if notes.len() >= max_posts {
            break;
        }

        let page: serde_json::Value = match ap_client.get_maybe_signed(&url, signing_key).await {
            Ok(r) if r.status().is_success() => match r.json().await {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!("[ApOutbox] ページ JSONパース失敗 ({}): {}", url, e);
                    break;
                }
            },
            Ok(r) => {
                tracing::info!("[ApOutbox] ページ HTTP {} ({})", r.status(), url);
                break;
            }
            Err(e) => {
                tracing::error!("[ApOutbox] ページ取得失敗 ({}): {}", url, e);
                break;
            }
        };

        let done = process_page(&page, &since, max_posts, &mut notes);
        if done {
            break;
        }
        next_url = page
            .get("next")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
    }

    Ok(notes)
}

/// ページ Value の orderedItems を処理してノートを追加する
/// 終了条件（件数/日付上限）に達した場合 true を返す
fn process_page(
    page: &serde_json::Value,
    since: &DateTime<Utc>,
    max_posts: usize,
    notes: &mut Vec<serde_json::Value>,
) -> bool {
    match page.get("orderedItems").and_then(|v| v.as_array()) {
        Some(items) => collect_notes(items, since, max_posts, notes),
        None => false,
    }
}

/// items スライスからノート（生JSON）を収集する
/// 終了条件に達した場合 true を返す
fn collect_notes(
    items: &[serde_json::Value],
    since: &DateTime<Utc>,
    max_posts: usize,
    notes: &mut Vec<serde_json::Value>,
) -> bool {
    for item in items {
        if notes.len() >= max_posts {
            return true;
        }
        if let Some(note) = extract_note_object(item, false) {
            if note
                .get("published")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                .map(|t| t < *since)
                .unwrap_or(false)
            {
                return true;
            }
            notes.push(note);
        }
    }
    false
}

/// 指定アクターの featured collection（ピン留め投稿, #61）を取得する。
/// Actor に `featured` フィールドが無い場合や取得・パースに失敗した場合は
/// ベストエフォートで空 Vec を返す（プロフィール表示自体は失敗させない）。
pub async fn fetch_ap_featured(
    ap_client: &ApClient,
    actor_uri: &str,
    signing_key: Option<(&str, &str)>,
) -> Result<Vec<serde_json::Value>, ApError> {
    let actor = ap_client
        .fetch_actor_with_key(actor_uri, signing_key)
        .await?;
    let featured = match actor.featured {
        Some(v) => v,
        None => return Ok(vec![]),
    };

    // bridgy-fed 等は featured に OrderedCollection をインライン埋め込みで返すため、
    // その場合は再取得せずそのまま使う。Mastodon 等の URL 文字列の場合のみ別途 GET する。
    let collection: serde_json::Value = if let Some(featured_url) = featured.as_str() {
        match ap_client.get_maybe_signed(featured_url, signing_key).await {
            Ok(r) if r.status().is_success() => match r.json().await {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!("[ApFeatured] JSONパース失敗: {}", e);
                    return Ok(vec![]);
                }
            },
            Ok(r) => {
                tracing::info!("[ApFeatured] HTTP {} ({})", r.status(), featured_url);
                return Ok(vec![]);
            }
            Err(e) => {
                tracing::error!("[ApFeatured] 取得失敗（スキップ）: {}", e);
                return Ok(vec![]);
            }
        }
    } else {
        featured
    };

    let items = collection
        .get("orderedItems")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    Ok(items
        .iter()
        .filter_map(|item| extract_note_object(item, true))
        .collect())
}

/// コレクションの要素から Note/Article オブジェクト本体（生JSON）を抽出する。
/// `Create` でラップされた形は常に対象。`allow_bare` なら `Note` を直接含む形
/// （featured collection での Mastodon 等の慣習）も対象にする。
fn extract_note_object(value: &serde_json::Value, allow_bare: bool) -> Option<serde_json::Value> {
    let item_type = value.get("type")?.as_str()?;
    let obj = match item_type {
        "Create" => value.get("object")?,
        _ if allow_bare => value,
        _ => return None,
    };
    if obj.is_string() {
        // object が URL 文字列のみ → 別途フェッチが必要（スキップ）
        return None;
    }
    let obj_type = obj.get("type")?.as_str()?;
    if obj_type != "Note" && obj_type != "Article" {
        return None;
    }
    Some(obj.clone())
}
