//! `media_bsky_variants`: Bsky の blob 上限に収めた lossy WebP（保存画像とは別物）。
//! 状態遷移は `pending` → `ready` / `failed`。

use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// 変換版 1 件。`ready` のときだけ blob の情報が入る。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BskyVariantRow {
    pub media_file_id: i64,
    pub status: String,
    pub sha256: Option<String>,
    pub size: Option<i64>,
    pub mime_type: Option<String>,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub created_at: DateTime<Utc>,
}

/// 変換が完了した blob（保存先を含む）。
pub struct ReadyVariant<'a> {
    pub sha256: &'a str,
    pub size: i64,
    pub mime_type: &'a str,
    pub width: i32,
    pub height: i32,
    pub storage_provider_id: i64,
    pub storage_key: &'a str,
}

/// 変換待ちとして登録する。新たに登録したときだけ真（既にあれば何もしない）。
pub async fn insert_pending(pool: &PgPool, media_file_id: i64) -> Result<bool, sqlx::Error> {
    let inserted: Option<i64> = sqlx::query_scalar(
        "INSERT INTO media_bsky_variants (media_file_id) VALUES ($1)
         ON CONFLICT DO NOTHING RETURNING media_file_id",
    )
    .bind(media_file_id)
    .fetch_optional(pool)
    .await?;
    Ok(inserted.is_some())
}

pub async fn find_many(pool: &PgPool, ids: &[i64]) -> Result<Vec<BskyVariantRow>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(
        "SELECT media_file_id, status, sha256, size, mime_type, width, height, created_at
         FROM media_bsky_variants WHERE media_file_id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await
}

/// `ready` にする。`pending` のときだけ更新する（並行して走った同じジョブが上書きしない）。
pub async fn mark_ready(
    pool: &PgPool,
    media_file_id: i64,
    v: &ReadyVariant<'_>,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE media_bsky_variants
         SET status = 'ready', sha256 = $2, size = $3, mime_type = $4, width = $5, height = $6,
             storage_provider_id = $7, storage_key = $8
         WHERE media_file_id = $1 AND status = 'pending'",
    )
    .bind(media_file_id)
    .bind(v.sha256)
    .bind(v.size)
    .bind(v.mime_type)
    .bind(v.width)
    .bind(v.height)
    .bind(v.storage_provider_id)
    .bind(v.storage_key)
    .execute(pool)
    .await
    .map(|r| r.rows_affected() > 0)
}

pub async fn mark_failed(pool: &PgPool, media_file_id: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE media_bsky_variants SET status = 'failed'
         WHERE media_file_id = $1 AND status = 'pending'",
    )
    .bind(media_file_id)
    .execute(pool)
    .await
    .map(|_| ())
}

/// 変換待ちの媒体 id（起動時リカバリが再 enqueue する）。
pub async fn pending_media_file_ids(pool: &PgPool) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT media_file_id FROM media_bsky_variants WHERE status = 'pending'")
        .fetch_all(pool)
        .await
}

/// 変換の材料（保存画像の保存先）。
#[derive(Debug, sqlx::FromRow)]
pub struct VariantSource {
    pub storage_provider_id: i64,
    pub storage_key: String,
    pub is_animated_image: bool,
}

pub async fn source(
    pool: &PgPool,
    media_file_id: i64,
) -> Result<Option<VariantSource>, sqlx::Error> {
    sqlx::query_as(
        "SELECT storage_provider_id, storage_key, is_animated_image
         FROM media_files WHERE id = $1",
    )
    .bind(media_file_id)
    .fetch_optional(pool)
    .await
}

/// `sha256` の変換版の `(mime_type, 公開URL)`（`getBlob` のリダイレクト先）。
pub async fn public_location_by_sha256(
    pool: &PgPool,
    sha256: &str,
) -> Result<Option<(String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT v.mime_type, rtrim(sp.public_url, '/') || '/' || v.storage_key
         FROM media_bsky_variants v
         JOIN storage_providers sp ON sp.id = v.storage_provider_id
         WHERE v.sha256 = $1 AND v.status = 'ready'
         LIMIT 1",
    )
    .bind(sha256)
    .fetch_optional(pool)
    .await
}

/// 変換版の S3 オブジェクトの場所（保存画像を消す前に控えて、行が消えた後に実体を消す）。
pub async fn storage_object(
    pool: &PgPool,
    media_file_id: i64,
) -> Result<Option<(i64, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT storage_provider_id, storage_key FROM media_bsky_variants
         WHERE media_file_id = $1 AND storage_key IS NOT NULL",
    )
    .bind(media_file_id)
    .fetch_optional(pool)
    .await
}

/// アバター・バナーが指す媒体のうち、変換版が `ready` になったものを使っている actor。
/// 変換の完了後にプロフィールを再コミットする対象。
pub async fn actors_using_as_profile_image(
    pool: &PgPool,
    media_file_id: i64,
) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM actors
         WHERE actor_type = 'local' AND (avatar_media_id = $1 OR banner_media_id = $1)",
    )
    .bind(media_file_id)
    .fetch_all(pool)
    .await
}

/// 変換待ちの媒体の用途。アバター・バナーにしている actor がいればその種別、いなければ投稿画像。
/// 用途は行に持たせていないので、起動時リカバリが再 enqueue するときに引き直す。
pub async fn profile_image_kind(
    pool: &PgPool,
    media_file_id: i64,
) -> Result<crate::traits::BskyImageKind, sqlx::Error> {
    use crate::traits::BskyImageKind;
    let kind: Option<String> = sqlx::query_scalar(
        "SELECT CASE WHEN EXISTS (SELECT 1 FROM actors WHERE avatar_media_id = $1) THEN 'avatar'
                     WHEN EXISTS (SELECT 1 FROM actors WHERE banner_media_id = $1) THEN 'banner'
                END",
    )
    .bind(media_file_id)
    .fetch_one(pool)
    .await?;
    Ok(match kind.as_deref() {
        Some("avatar") => BskyImageKind::Avatar,
        Some("banner") => BskyImageKind::Banner,
        _ => BskyImageKind::Post,
    })
}

/// Bsky の blob 上限（1MB）を超えるのに、変換版を持たないローカル actor のアバター・バナー
/// （この機能より前にアップロードされたもの）。
pub async fn oversize_profile_images_without_variant(
    pool: &PgPool,
) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT DISTINCT mf.id
         FROM actors a
         JOIN media_files mf ON mf.id = a.avatar_media_id OR mf.id = a.banner_media_id
         WHERE a.actor_type = 'local' AND mf.size > 1000000 AND NOT mf.is_animated_image
           AND NOT EXISTS (SELECT 1 FROM media_bsky_variants v WHERE v.media_file_id = mf.id)",
    )
    .fetch_all(pool)
    .await
}
