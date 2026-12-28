use axum::{
    extract::{Path, State},
    http::StatusCode,
    Json,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use seiran_common::edit_diff::Edit;
use seiran_common::generate_snowflake_id;
use seiran_common::repository::{CategoryRename, EmojiEdit, EmojiRow};

use crate::error::ApiError;
use crate::AppState;

// ─── レスポンス DTO ────────────────────────────────────────────────────────

#[derive(Serialize)]
pub struct EmojiResponse {
    pub id: String,
    pub shortcode: String,
    pub media_file_id: String,
    pub category: Option<String>,
    /// タグ（#49）。ピッカーの部分一致対象。
    pub tags: Vec<String>,
    /// ライセンス情報（#63）。1行テキスト、任意項目。
    pub license: Option<String>,
    pub created_at: DateTime<Utc>,
    /// 画像プレビュー用 URL。`list_emojis` のみ解決済み、`create_emoji` の直後レスポンスは
    /// `None`（呼び出し元は登録後に一覧を再取得するため実害はない）。
    pub url: Option<String>,
    /// 画像の実寸とプレースホルダ（一覧の並べ方に使う）。`url` と同じく `list_emojis` のみ。
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub blurhash: Option<String>,
}

impl From<EmojiRow> for EmojiResponse {
    fn from(r: EmojiRow) -> Self {
        Self {
            id: r.id.to_string(),
            shortcode: r.shortcode,
            media_file_id: r.media_file_id.to_string(),
            category: r.category,
            tags: r.tags,
            license: r.license,
            created_at: r.created_at,
            url: r.url,
            width: r.width,
            height: r.height,
            blurhash: r.blurhash,
        }
    }
}

// ─── リクエスト DTO ────────────────────────────────────────────────────────

#[derive(Deserialize)]
pub struct CreateEmojiRequest {
    pub shortcode: String,
    /// JS Number の 53bit 精度では snowflake ID を正確に表現できないため文字列で受け取る。
    pub media_file_id: String,
    pub category: Option<String>,
    /// タグ（#49）。省略時は空。
    pub tags: Option<Vec<String>>,
    /// ライセンス情報（#63）。1行テキスト、任意項目。
    pub license: Option<String>,
}

#[derive(Deserialize)]
pub struct UpdateEmojiRequest {
    /// いずれも省略時は現在値を保持する。差分 `{"from": 編集前, "to": 編集後}` か編集後の
    /// 値だけ（上書き）（`seiran_common::edit_diff`）。
    pub category: Option<Edit<String>>,
    pub tags: Option<Edit<Vec<String>>>,
    pub license: Option<Edit<String>>,
}

/// カテゴリの改名。`from`・`to` は `seiran_common::edit_diff` と同じ「編集前・編集後」。
#[derive(Deserialize)]
pub struct RenameCategoryRequest {
    pub from: String,
    pub to: String,
    /// 画面がそのカテゴリに表示していた絵文字の ID。
    pub emoji_ids: Vec<String>,
    /// `to` がすでにあるカテゴリでも、まとめてよいか。
    #[serde(default)]
    pub merge: bool,
}

#[derive(Serialize)]
pub struct RenameCategoryResponse {
    pub renamed: u64,
}

/// shortcode を検証する。`custom_emojis.shortcode` は `VARCHAR(100)` のため、文字種チェックに
/// 加えて長さも検証する（超過分は DB 側の "value too long" エラーとなり 500 として露出してしまう）。
pub(crate) fn validate_shortcode(shortcode: &str) -> Result<(), ApiError> {
    if !seiran_common::repository::is_valid_emoji_shortcode(shortcode) {
        return Err(ApiError::BadRequest("INVALID_SHORTCODE".to_owned()));
    }
    Ok(())
}

/// category を検証する。`custom_emojis.category` は `VARCHAR(100)` のため長さを検証する
/// （超過分は DB 側の "value too long" エラーとなり 500 として露出してしまう）。
pub(crate) fn validate_category(category: &str) -> Result<(), ApiError> {
    if category.chars().count() > 100 {
        return Err(ApiError::BadRequest("CATEGORY_TOO_LONG".to_owned()));
    }
    Ok(())
}

/// ライセンス情報を正規化する（#63）。トリムし、改行・タブ以外の制御文字を含む場合は不正として弾く。
/// ライセンス全文（Apache License 2.0 の条文等）は複数行になるのが通例のため、改行自体は許容する。
pub(crate) fn normalize_license(license: &str) -> Result<String, ApiError> {
    let trimmed = license.trim();
    if trimmed
        .chars()
        .any(|c| c.is_control() && c != '\n' && c != '\r' && c != '\t')
    {
        return Err(ApiError::BadRequest("INVALID_LICENSE".to_owned()));
    }
    Ok(trimmed.to_string())
}

/// タグを正規化する（#49）。
/// トリム → 空要素除去 → 重複除去。ホワイトスペースを含むタグは不正として弾く。
pub(crate) fn normalize_tags(tags: &[String]) -> Result<Vec<String>, ApiError> {
    let mut out: Vec<String> = Vec::new();
    for t in tags {
        let t = t.trim();
        if t.is_empty() {
            continue;
        }
        if t.chars().any(char::is_whitespace) {
            return Err(ApiError::BadRequest("INVALID_TAG".to_owned()));
        }
        let t = t.to_string();
        if !out.contains(&t) {
            out.push(t);
        }
    }
    Ok(out)
}

// ─── エラー変換 ───────────────────────────────────────────────────────────

fn map_emoji_db_error(e: sqlx::Error) -> ApiError {
    if let sqlx::Error::Database(ref db_err) = e {
        // PostgreSQL unique violation: error code 23505
        if db_err.code().as_deref() == Some("23505") {
            return ApiError::Conflict("SHORTCODE_TAKEN");
        }
        // foreign key violation: error code 23503（media_file_id が media_files に存在しない）
        if db_err.code().as_deref() == Some("23503") {
            return ApiError::BadRequest("MEDIA_FILE_NOT_FOUND".to_owned());
        }
    }
    ApiError::Internal(e.to_string())
}

// ─── ハンドラ ─────────────────────────────────────────────────────────────

/// GET /api/admin/emojis
pub async fn list_emojis(
    State(state): State<AppState>,
) -> Result<Json<Vec<EmojiResponse>>, ApiError> {
    let rows = state
        .emojis
        .list_all()
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    Ok(Json(rows.into_iter().map(Into::into).collect()))
}

/// POST /api/admin/emojis
pub async fn create_emoji(
    State(state): State<AppState>,
    Json(req): Json<CreateEmojiRequest>,
) -> Result<Json<EmojiResponse>, ApiError> {
    let row = register_emoji(
        &state,
        &req.shortcode,
        &req.media_file_id,
        req.category.as_deref(),
        req.tags.as_deref().unwrap_or(&[]),
        req.license.as_deref(),
    )
    .await?;
    Ok(Json(row.into()))
}

/// カスタム絵文字を登録する（`POST /api/admin/emojis` と Misskey 互換 `admin/emoji/add` 共通）。
/// 検証・正規化・一意制約違反の変換をここに集約する。
pub(crate) async fn register_emoji(
    state: &AppState,
    shortcode: &str,
    media_file_id: &str,
    category: Option<&str>,
    tags: &[String],
    license: Option<&str>,
) -> Result<EmojiRow, ApiError> {
    validate_shortcode(shortcode)?;
    if let Some(c) = category {
        validate_category(c)?;
    }

    let media_file_id: i64 = media_file_id
        .parse()
        .map_err(|_| ApiError::BadRequest("INVALID_MEDIA_FILE_ID".to_owned()))?;

    let tags = normalize_tags(tags)?;
    let license = license.map(normalize_license).transpose()?;
    let id = generate_snowflake_id(Utc::now());

    state
        .emojis
        .insert(
            id,
            shortcode,
            media_file_id,
            category,
            &tags,
            license.as_deref(),
        )
        .await
        .map_err(map_emoji_db_error)
}

/// PATCH /api/admin/emojis/:id — カテゴリ・タグ・ライセンスを更新する（#49, #63）。
pub async fn update_emoji(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    Json(req): Json<UpdateEmojiRequest>,
) -> Result<Json<EmojiResponse>, ApiError> {
    if let Some(c) = &req.category {
        validate_category(c.target())?;
    }
    let tags = match req.tags {
        Some(edit) => {
            let normalized = normalize_tags(edit.target())?;
            Some(edit.map_target(|_| normalized))
        }
        None => None,
    };
    let license = match req.license {
        Some(edit) => {
            let normalized = normalize_license(edit.target())?;
            Some(edit.map_target(|_| normalized))
        }
        None => None,
    };

    let row = state
        .emojis
        .update(
            id,
            EmojiEdit {
                category: req.category,
                tags,
                license,
            },
        )
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))??;

    row.map(|r| Json(r.into()))
        .ok_or(ApiError::NotFound("EMOJI_NOT_FOUND"))
}

/// POST /api/admin/emojis/categories/rename — カテゴリを改名する。別の画面の変更と重なったら
/// 何も変えず `EDIT_CONFLICT`。
pub async fn rename_category(
    State(state): State<AppState>,
    Json(req): Json<RenameCategoryRequest>,
) -> Result<Json<RenameCategoryResponse>, ApiError> {
    // 未設定は「カテゴリ」ではないので、改名の元にも先にもできない。
    if req.from.trim().is_empty() || req.to.trim().is_empty() {
        return Err(ApiError::BadRequest("INVALID_CATEGORY".to_owned()));
    }
    validate_category(req.to.trim())?;
    let emoji_ids = req
        .emoji_ids
        .iter()
        .map(|id| id.parse::<i64>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ApiError::BadRequest("INVALID_EMOJI_ID".to_owned()))?;

    let renamed = state
        .emojis
        .rename_category(CategoryRename {
            from: &req.from,
            to: &req.to,
            emoji_ids: &emoji_ids,
            merge: req.merge,
        })
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))??;
    Ok(Json(RenameCategoryResponse { renamed }))
}

/// DELETE /api/admin/emojis/:id
pub async fn delete_emoji(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> Result<StatusCode, ApiError> {
    let deleted = state
        .emojis
        .delete(id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    if !deleted {
        return Err(ApiError::NotFound("EMOJI_NOT_FOUND"));
    }

    Ok(StatusCode::NO_CONTENT)
}
