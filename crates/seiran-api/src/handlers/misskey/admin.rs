//! Misskey 本家の管理系エンドポイントのうち、絵文字登録ボットのような外部ツールが使うもの。
//!
//! - `admin/show-users`（moderator 以上）: 管理者・モデレーターの判別用。ロールで絞り込める
//!   `state`（`admin` / `moderator` / `adminOrModerator`）だけに対応する。
//! - `admin/emoji/list` / `admin/emoji/list-remote` / `admin/emoji/add`（絵文字管理者以上）。
//!
//! ロールの検査はルーティング側の middleware（`report_moderator_only` / `emoji_admin_only`）が行う。
//! 絵文字の検証・登録は `admin/emojis`（カスタム API）と同じ `register_emoji` を使う。

use axum::{extract::State, Json};
use serde::Deserialize;
use serde_json::{json, Value};

use seiran_common::repository::RemoteEmojiIdPage;

use crate::error::ApiError;
use crate::handlers::admin::emojis::register_emoji;
use crate::AppState;

use super::convert::build_users_detailed;
use super::types::MisskeyUserDetailed;

const DEFAULT_LIMIT: i64 = 10;
const MAX_LIMIT: i64 = 100;

fn internal(e: impl ToString) -> ApiError {
    ApiError::Internal(e.to_string())
}

fn clamp_limit(limit: Option<i64>) -> usize {
    limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT) as usize
}

fn parse_id(v: &Option<String>) -> Result<Option<i64>, ApiError> {
    v.as_deref()
        .map(|s| {
            s.parse::<i64>()
                .map_err(|_| ApiError::BadRequest("INVALID_ID".to_owned()))
        })
        .transpose()
}

/// Misskey のページング規約（`sinceId`/`untilId`/`limit`）を適用する。
/// 既定は新しい順。`sinceId` だけ指定されたときは、その直後から古い順に `limit` 件返す。
fn page_by_id<T>(
    mut items: Vec<T>,
    id_of: impl Fn(&T) -> i64,
    since_id: Option<i64>,
    until_id: Option<i64>,
    limit: usize,
) -> Vec<T> {
    items
        .retain(|i| since_id.is_none_or(|s| id_of(i) > s) && until_id.is_none_or(|u| id_of(i) < u));
    if since_id.is_some() && until_id.is_none() {
        items.sort_by_key(|i| id_of(i));
    } else {
        items.sort_by_key(|i| std::cmp::Reverse(id_of(i)));
    }
    items.truncate(limit);
    items
}

/// `EmojiDetailed`。絵文字ごとの `isSensitive`・`localOnly`・リアクション用ロール制限は
/// seiran に無いため固定値を返す。
fn emoji_detailed(
    id: i64,
    name: &str,
    host: Option<&str>,
    url: Option<&str>,
    category: Option<&str>,
    aliases: &[String],
    license: Option<&str>,
) -> Value {
    json!({
        "id": id.to_string(),
        "aliases": aliases,
        "name": name,
        "category": category,
        "host": host,
        "url": url.unwrap_or(""),
        "license": license,
        "isSensitive": false,
        "localOnly": false,
        "roleIdsThatCanBeUsedThisEmojiAsReaction": [],
    })
}

/// 空白区切りの単語すべてが、それぞれ名前かエイリアスのどれかに部分一致するか。
fn matches_query(query: &Option<String>, name: &str, aliases: &[String]) -> bool {
    let query = query.as_deref().unwrap_or_default().to_lowercase();
    let name = name.to_lowercase();
    let aliases: Vec<String> = aliases.iter().map(|a| a.to_lowercase()).collect();
    query
        .split_whitespace()
        .all(|word| name.contains(word) || aliases.iter().any(|a| a.contains(word)))
}

// ─── admin/show-users ────────────────────────────────────────────────────────

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ShowUsersBody {
    limit: Option<i64>,
    offset: Option<i64>,
    state: Option<String>,
    origin: Option<String>,
}

/// POST /api/admin/show-users
pub async fn show_users(
    State(state): State<AppState>,
    Json(body): Json<ShowUsersBody>,
) -> Result<Json<Vec<MisskeyUserDetailed>>, ApiError> {
    let roles: &[&str] = match body.state.as_deref().unwrap_or("all") {
        "admin" => &["admin"],
        "moderator" => &["moderator"],
        "adminOrModerator" => &["admin", "moderator"],
        _ => return Err(ApiError::BadRequest("UNSUPPORTED_STATE".to_owned())),
    };
    // 本サーバーのユーザーはすべてローカル。
    if body.origin.as_deref() == Some("remote") {
        return Ok(Json(Vec::new()));
    }
    let roles: Vec<String> = roles.iter().map(|r| (*r).to_owned()).collect();
    let ids = state
        .users
        .list_local_actor_ids_by_roles(
            &roles,
            clamp_limit(body.limit) as i64,
            body.offset.unwrap_or(0).max(0),
        )
        .await
        .map_err(internal)?;
    let actors = state.actors.find_by_ids(&ids).await.map_err(internal)?;
    let mut by_id = build_users_detailed(&state, &actors, None).await;
    Ok(Json(ids.iter().filter_map(|id| by_id.remove(id)).collect()))
}

// ─── admin/emoji/* ───────────────────────────────────────────────────────────

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct EmojiListBody {
    query: Option<String>,
    host: Option<String>,
    limit: Option<i64>,
    since_id: Option<String>,
    until_id: Option<String>,
}

/// POST /api/admin/emoji/list（ローカル絵文字）
pub async fn emoji_list(
    State(state): State<AppState>,
    Json(body): Json<EmojiListBody>,
) -> Result<Json<Vec<Value>>, ApiError> {
    let rows = state.emojis.list_all().await.map_err(internal)?;
    let rows: Vec<_> = rows
        .into_iter()
        .filter(|r| matches_query(&body.query, &r.shortcode, &r.tags))
        .collect();
    let rows = page_by_id(
        rows,
        |r| r.id,
        parse_id(&body.since_id)?,
        parse_id(&body.until_id)?,
        clamp_limit(body.limit),
    );
    Ok(Json(
        rows.iter()
            .map(|r| {
                emoji_detailed(
                    r.id,
                    &r.shortcode,
                    None,
                    r.url.as_deref(),
                    r.category.as_deref(),
                    &r.tags,
                    r.license.as_deref(),
                )
            })
            .collect(),
    ))
}

/// POST /api/admin/emoji/list-remote（受信で見つけたリモート絵文字）。`host` 指定で絞り込む。
pub async fn emoji_list_remote(
    State(state): State<AppState>,
    Json(body): Json<EmojiListBody>,
) -> Result<Json<Vec<Value>>, ApiError> {
    let keyword = body
        .query
        .as_deref()
        .map(str::trim)
        .filter(|q| !q.is_empty());
    let rows = state
        .remote_emojis
        .list_by_id(RemoteEmojiIdPage {
            keyword,
            host: body.host.as_deref(),
            since_id: parse_id(&body.since_id)?,
            until_id: parse_id(&body.until_id)?,
            limit: clamp_limit(body.limit) as i64,
        })
        .await
        .map_err(internal)?;
    Ok(Json(
        rows.iter()
            .map(|r| {
                emoji_detailed(
                    r.id,
                    &r.shortcode,
                    Some(&r.domain),
                    Some(&r.image_url),
                    None,
                    &r.tags,
                    r.license.as_deref(),
                )
            })
            .collect(),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmojiAddBody {
    name: String,
    file_id: String,
    category: Option<String>,
    #[serde(default)]
    aliases: Vec<String>,
    license: Option<String>,
}

/// POST /api/admin/emoji/add。`fileId` は `drive/files/create` が返す ID（= `media_files.id`）。
pub async fn emoji_add(
    State(state): State<AppState>,
    Json(body): Json<EmojiAddBody>,
) -> Result<Json<Value>, ApiError> {
    let category = body.category.as_deref().filter(|c| !c.trim().is_empty());
    let license = body.license.as_deref().filter(|l| !l.trim().is_empty());
    let row = register_emoji(
        &state,
        &body.name,
        &body.file_id,
        category,
        &body.aliases,
        license,
    )
    .await?;
    Ok(Json(json!({ "id": row.id.to_string() })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_is_newest_first_by_default() {
        let v = page_by_id(vec![1, 3, 2, 5, 4], |i| *i, None, None, 3);
        assert_eq!(v, vec![5, 4, 3]);
    }

    #[test]
    fn page_since_id_is_oldest_first() {
        let v = page_by_id(vec![1, 3, 2, 5, 4], |i| *i, Some(2), None, 2);
        assert_eq!(v, vec![3, 4]);
    }

    #[test]
    fn page_until_id_excludes_boundary() {
        let v = page_by_id(vec![1, 3, 2, 5, 4], |i| *i, None, Some(4), 10);
        assert_eq!(v, vec![3, 2, 1]);
    }

    #[test]
    fn query_matches_name_or_alias_case_insensitively() {
        let q = Some("CAT".to_owned());
        assert!(matches_query(&q, "nyan_cat", &[]));
        assert!(matches_query(&q, "x", &["black-cat".to_owned()]));
        assert!(!matches_query(&q, "dog", &["puppy".to_owned()]));
        assert!(matches_query(&None, "anything", &[]));
    }
}
