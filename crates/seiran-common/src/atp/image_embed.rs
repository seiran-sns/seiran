//! `app.bsky.embed.images` に載せる画像の解決。
//!
//! Bsky の画像 blob には 1 つ 2MB の上限があり、超えるレコードは bsky.app が検証に失敗して
//! フィードから落とす。保存画像がそれを超えるときは、変換版（`media_bsky_variants`、
//! `Job::BskyImageVariant` が作る lossy WebP）の blob を載せる。変換が終わっていなければ
//! 投稿の Bsky コミットを待たせる（`Job::BskyPostCommitDeferred`）。

use crate::atp::repo::{cid_from_sha256_hex, BskyImage};
use crate::repository::media_bsky_variant::{self, BskyVariantRow};
use crate::repository::media_file::EmbedCandidateRow;
use crate::storage::MediaKind;

/// `app.bsky.embed.images` の上限（AT Protocol 仕様）。
pub const MAX_EMBED_IMAGES: usize = 4;

/// 画像群の解決結果。
#[derive(Debug)]
pub enum ImagesState {
    /// そのまま載せられる。
    Ready(Vec<BskyImage>),
    /// 変換版の完了待ち（先頭の未完了 `media_files.id`）。
    Pending(i64),
    /// 変換できなかった画像がある。
    Failed,
}

#[derive(Debug)]
pub struct ImagesResolution {
    pub state: ImagesState,
    /// このときに新しく変換待ちとして登録した媒体。呼び出し元が `Job::BskyImageVariant` を積む
    /// （変換版を持たない、この機能より前にアップロードされた画像）。
    pub to_convert: Vec<i64>,
}

fn image_from_row(row: &EmbedCandidateRow) -> Option<BskyImage> {
    // CID 生成に失敗したものはスキップ
    cid_from_sha256_hex(&row.sha256).ok()?;
    Some(BskyImage {
        sha256_hex: row.sha256.clone(),
        mime_type: row.mime_type.clone(),
        size: row.size,
        width: row.width.unwrap_or(0),
        height: row.height.unwrap_or(0),
        alt: String::new(),
    })
}

fn image_from_variant(variant: &BskyVariantRow) -> Option<BskyImage> {
    let sha256 = variant.sha256.as_ref()?;
    cid_from_sha256_hex(sha256).ok()?;
    Some(BskyImage {
        sha256_hex: sha256.clone(),
        mime_type: variant.mime_type.clone()?,
        size: variant.size?,
        width: variant.width.unwrap_or(0),
        height: variant.height.unwrap_or(0),
        alt: String::new(),
    })
}

/// 保存画像をそのまま 1 件の `BskyImage` にする（変換版を使わない単独の添付向け）。
pub fn stored_image(row: &EmbedCandidateRow) -> Option<BskyImage> {
    image_from_row(row)
}

/// 静止画の添付（先頭 `MAX_EMBED_IMAGES` 枚）を `BskyImage` にする。
pub async fn resolve_post_images(
    pool: &sqlx::PgPool,
    rows: &[EmbedCandidateRow],
) -> Result<ImagesResolution, sqlx::Error> {
    let max_bytes = MediaKind::Post
        .bsky_blob_max_bytes()
        .expect("投稿画像には Bsky の上限がある") as i64;
    let candidates: Vec<&EmbedCandidateRow> = rows
        .iter()
        .filter(|r| r.mime_type.starts_with("image/") && !r.is_animated_image)
        .take(MAX_EMBED_IMAGES)
        .collect();

    let oversize_ids: Vec<i64> = candidates
        .iter()
        .filter(|r| r.size > max_bytes)
        .map(|r| r.id)
        .collect();
    let variants = media_bsky_variant::find_many(pool, &oversize_ids).await?;

    let mut images = Vec::new();
    let mut pending: Option<i64> = None;
    let mut failed = false;
    let mut to_convert = Vec::new();
    for row in candidates {
        if row.size <= max_bytes {
            images.extend(image_from_row(row));
            continue;
        }
        match variants.iter().find(|v| v.media_file_id == row.id) {
            Some(v) if v.status == "ready" => match image_from_variant(v) {
                Some(image) => images.push(image),
                None => failed = true,
            },
            Some(v) if v.status == "failed" => failed = true,
            Some(_) => {
                pending.get_or_insert(row.id);
            }
            None => {
                if media_bsky_variant::insert_pending(pool, row.id).await? {
                    to_convert.push(row.id);
                }
                pending.get_or_insert(row.id);
            }
        }
    }

    let state = if failed {
        ImagesState::Failed
    } else if let Some(id) = pending {
        ImagesState::Pending(id)
    } else {
        ImagesState::Ready(images)
    };
    Ok(ImagesResolution { state, to_convert })
}
