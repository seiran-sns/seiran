//! リモートサーバー由来のカスタム絵文字カタログの一覧・インポート（#73）
//!
//! ## API
//! - `GET  /api/admin/emojis/remote?keyword=&until_last_seen_at=&until_id=&limit=` — AP受信で見つけた
//!   リモート絵文字の一覧（直近に見つかった順。カーソルは前ページ末尾の `lastSeenAt` と `id`）
//! - `GET  /api/admin/emojis/remote/lookup?shortcode=&image_url=&domain=` — 表示中の絵文字に対応する
//!   カタログの1件（無ければ `null`）
//! - `POST /api/admin/emojis/remote/import` — 指定の画像URLを取り込み、ローカルの
//!   カスタム絵文字として登録する

use axum::{
    extract::{Query, State},
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use seiran_common::{generate_snowflake_id, prepare_image, MediaKind};

use super::emojis::{
    normalize_license, normalize_tags, validate_category, validate_shortcode, EmojiResponse,
};
use crate::error::ApiError;
use crate::handlers::media_proxy::fetch_validated;
use crate::handlers::media_store;
use crate::AppState;

const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 100;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteEmojiResponse {
    pub id: String,
    pub shortcode: String,
    pub domain: String,
    pub image_url: String,
    pub tags: Vec<String>,
    pub license: Option<String>,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
}

impl From<seiran_common::repository::RemoteEmojiRow> for RemoteEmojiResponse {
    fn from(r: seiran_common::repository::RemoteEmojiRow) -> Self {
        Self {
            id: r.id.to_string(),
            shortcode: r.shortcode,
            domain: r.domain,
            image_url: r.image_url,
            tags: r.tags,
            license: r.license,
            first_seen_at: r.first_seen_at,
            last_seen_at: r.last_seen_at,
        }
    }
}

#[derive(Deserialize)]
pub struct ListRemoteEmojisQuery {
    pub keyword: Option<String>,
    pub until_last_seen_at: Option<DateTime<Utc>>,
    pub until_id: Option<i64>,
    pub limit: Option<i64>,
}

/// `GET /api/admin/emojis/remote`
pub async fn list_remote_emojis(
    State(state): State<AppState>,
    Query(query): Query<ListRemoteEmojisQuery>,
) -> Result<Json<Vec<RemoteEmojiResponse>>, ApiError> {
    let keyword = query
        .keyword
        .as_deref()
        .map(str::trim)
        .filter(|k| !k.is_empty());
    let until = query.until_last_seen_at.zip(query.until_id);
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let rows = state
        .remote_emojis
        .list_recent(keyword, until, limit)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

#[derive(Deserialize)]
pub struct LookupRemoteEmojiQuery {
    pub shortcode: String,
    pub image_url: String,
    pub domain: Option<String>,
}

/// `GET /api/admin/emojis/remote/lookup`
pub async fn lookup_remote_emoji(
    State(state): State<AppState>,
    Query(query): Query<LookupRemoteEmojiQuery>,
) -> Result<Json<Option<RemoteEmojiResponse>>, ApiError> {
    let row = state
        .remote_emojis
        .find_displayed(&query.shortcode, &query.image_url, query.domain.as_deref())
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    Ok(Json(row.map(Into::into)))
}

#[derive(Deserialize)]
pub struct ImportRemoteEmojiRequest {
    /// ローカル登録時の shortcode（通常はリモートの shortcode をそのまま渡す）。
    pub shortcode: String,
    /// 取り込む画像の URL（`remote_emojis.image_url` またはNoteCard表示中の絵文字画像URL）。
    pub image_url: String,
    pub category: Option<String>,
    pub tags: Option<Vec<String>>,
    /// 省略時はリモートで設定されていたライセンス文言をフロント側で初期値として渡す想定。
    pub license: Option<String>,
}

fn map_emoji_db_error(e: sqlx::Error) -> ApiError {
    if let sqlx::Error::Database(ref db_err) = e {
        if db_err.code().as_deref() == Some("23505") {
            return ApiError::Conflict("SHORTCODE_TAKEN");
        }
    }
    ApiError::Internal(e.to_string())
}

/// `POST /api/admin/emojis/remote/import`
pub async fn import_remote_emoji(
    State(state): State<AppState>,
    Json(req): Json<ImportRemoteEmojiRequest>,
) -> Result<Json<EmojiResponse>, ApiError> {
    validate_shortcode(&req.shortcode)?;
    if let Some(ref c) = req.category {
        validate_category(c)?;
    }

    let tags = normalize_tags(req.tags.as_deref().unwrap_or(&[]))?;
    let license = match req.license {
        Some(ref l) if !l.trim().is_empty() => Some(normalize_license(l)?),
        _ => None,
    };

    let (image_bytes, _content_type) = fetch_validated(&req.image_url, &["image/"]).await?;
    let pipeline = prepare_image(&image_bytes, MediaKind::Emoji)
        .map_err(|e| ApiError::BadRequest(format!("画像処理エラー: {e}")))?;
    let media_file_id = media_store::store_image(&state, pipeline, None)
        .await?
        .record
        .id;

    let id = generate_snowflake_id(Utc::now());
    let row = state
        .emojis
        .insert(
            id,
            &req.shortcode,
            media_file_id,
            req.category.as_deref(),
            &tags,
            license.as_deref(),
        )
        .await
        .map_err(map_emoji_db_error)?;

    Ok(Json(row.into()))
}
