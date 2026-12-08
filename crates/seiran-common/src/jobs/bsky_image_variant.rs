//! ⑧ Bsky 向け画像変換 (`bsky_image_variant`)
//!
//! 保存画像（`media_files`）が Bsky の blob 上限（投稿画像 2MB、アバター・バナー 1MB）を
//! 超えるとき、Bsky に載せる分だけの lossy WebP を作って `media_bsky_variants` に保存する。
//! 保存画像は変えない（AP・画面には従来どおり元の画質を出す）。
//!
//! 変換は CPU を使うので `spawn_blocking` で実行する。投稿は変換が `ready` になるまで
//! Bsky へのコミットを待つ（`Job::BskyPostCommitDeferred`）。アバター・バナーは変換前の
//! blob でいったんコミットされうるので、完了時にプロフィールを再コミットして差し替える。
//!
//! **`media_file_id` 単位の排他ロック**: 起動時リカバリが `pending` の行を無条件で再 enqueue
//! するため、同じ媒体に複数のジョブが同時に走りうる。`advisory_lock::try_acquire` で排他する。

use std::sync::Arc;

use crate::queue::worker::JobContext;
use crate::repository::media_bsky_variant::{self, ReadyVariant};
use crate::repository::{
    PgPinnedPostsRepository, PgPostRepository, PgStorageProviderRepository,
    StorageProviderRepository,
};
use crate::storage::media_store::check_quota;
use crate::storage::{make_bsky_variant, select_provider, MediaKind, S3StorageClient};
use crate::traits::BskyImageKind;

impl From<BskyImageKind> for MediaKind {
    fn from(kind: BskyImageKind) -> Self {
        match kind {
            BskyImageKind::Post => MediaKind::Post,
            BskyImageKind::Avatar => MediaKind::Avatar,
            BskyImageKind::Banner => MediaKind::Banner,
        }
    }
}

pub async fn handle(
    media_file_id: i64,
    kind: BskyImageKind,
    ctx: Arc<JobContext>,
) -> Result<(), String> {
    let Some(pool) = ctx.db_pool.as_ref() else {
        tracing::warn!(
            "[BskyImageVariant] DB pool 未設定のためスキップ (media_file_id={})",
            media_file_id
        );
        return Ok(());
    };

    let Some(lock_conn) = crate::advisory_lock::try_acquire(pool, media_file_id).await? else {
        tracing::info!(
            "[BskyImageVariant] media_file_id={} は既に別のジョブが処理中のためスキップ",
            media_file_id
        );
        return Ok(());
    };
    let result = convert(media_file_id, kind, pool, &ctx).await;
    crate::advisory_lock::release(lock_conn, media_file_id).await;

    // 完了後の再コミットは、ロックを手放してから行う。
    if matches!(result, Ok(true)) && kind != BskyImageKind::Post {
        recommit_profiles(media_file_id, pool, &ctx).await;
    }
    result.map(|_| ())
}

/// 変換して `ready` にした（またはもう決着している）なら `Ok(true)` 相当を返す。
/// 返り値が真なのは、このジョブが `ready` にしたときだけ。
async fn convert(
    media_file_id: i64,
    kind: BskyImageKind,
    pool: &sqlx::PgPool,
    ctx: &JobContext,
) -> Result<bool, String> {
    let rows = media_bsky_variant::find_many(pool, &[media_file_id])
        .await
        .map_err(|e| format!("変換版の取得失敗: {}", e))?;
    if !rows.iter().any(|r| r.status == "pending") {
        return Ok(false);
    }

    let Some(source) = media_bsky_variant::source(pool, media_file_id)
        .await
        .map_err(|e| format!("保存画像の取得失敗: {}", e))?
    else {
        return fail(pool, media_file_id, "保存画像が見つからない").await;
    };
    if source.is_animated_image {
        return fail(pool, media_file_id, "アニメーション画像は変換しない").await;
    }
    let Some(max_bytes) = MediaKind::from(kind).bsky_blob_max_bytes() else {
        return fail(pool, media_file_id, "Bsky に載せない種別").await;
    };
    let Some(encryption_key) = ctx.encryption_key.clone() else {
        return Err("暗号鍵が未設定".to_string());
    };

    let storage_repo = PgStorageProviderRepository::new(pool.clone(), encryption_key);
    let source_provider = storage_repo
        .find_by_id(source.storage_provider_id)
        .await
        .map_err(|e| format!("保存先の取得失敗: {}", e))?
        .ok_or_else(|| "保存先が見つからない".to_string())?;
    let stored = S3StorageClient::new(&source_provider)
        .get(&source.storage_key)
        .await
        .map_err(|e| format!("保存画像の読み込み失敗: {}", e))?;

    let media_kind = MediaKind::from(kind);
    let variant = match tokio::task::spawn_blocking(move || {
        make_bsky_variant(&stored, media_kind, max_bytes)
    })
    .await
    .map_err(|e| format!("変換タスクの失敗: {}", e))?
    {
        Ok(v) => v,
        Err(e) => return fail(pool, media_file_id, &format!("画像の変換失敗: {}", e)).await,
    };

    let provider = select_provider(&storage_repo, variant.size)
        .await
        .map_err(|e| format!("保存先の選択失敗: {}", e))?;
    check_quota(&storage_repo, &provider, variant.size)
        .await
        .map_err(|e| format!("容量確認失敗: {}", e))?;
    let storage_key = format!("bsky-variants/{}.webp", uuid::Uuid::new_v4());
    let s3 = S3StorageClient::new(&provider);
    s3.put(&storage_key, variant.data, &variant.mime_type)
        .await
        .map_err(|e| format!("変換版の保存失敗: {}", e))?;

    let marked = media_bsky_variant::mark_ready(
        pool,
        media_file_id,
        &ReadyVariant {
            sha256: &variant.sha256,
            size: variant.size,
            mime_type: &variant.mime_type,
            width: variant.width as i32,
            height: variant.height as i32,
            storage_provider_id: provider.id,
            storage_key: &storage_key,
        },
    )
    .await
    .map_err(|e| format!("変換版の記録失敗: {}", e))?;
    if !marked {
        // 別のジョブが先に決着した。こちらの実体は参照されないので消す。
        let _ = s3.delete(&storage_key).await;
        return Ok(false);
    }
    tracing::info!(
        "[BskyImageVariant] 変換完了 media_file_id={} size={} {}x{}",
        media_file_id,
        variant.size,
        variant.width,
        variant.height
    );
    Ok(true)
}

/// 変換できない入力は再試行しても同じなので、`failed` にして終える（再試行させない）。
async fn fail(pool: &sqlx::PgPool, media_file_id: i64, reason: &str) -> Result<bool, String> {
    tracing::warn!(
        "[BskyImageVariant] 変換できないため failed media_file_id={}: {}",
        media_file_id,
        reason
    );
    media_bsky_variant::mark_failed(pool, media_file_id)
        .await
        .map_err(|e| format!("failed への更新失敗: {}", e))?;
    Ok(false)
}

/// この媒体をアバター・バナーにしているローカル actor のプロフィールを再コミットする。
async fn recommit_profiles(media_file_id: i64, pool: &sqlx::PgPool, ctx: &JobContext) {
    let Some(atp_service) = ctx.atp_service.as_ref() else {
        return;
    };
    let actor_ids =
        match media_bsky_variant::actors_using_as_profile_image(pool, media_file_id).await {
            Ok(ids) => ids,
            Err(e) => {
                tracing::error!(
                    "[BskyImageVariant] プロフィール再コミット対象の取得失敗: {}",
                    e
                );
                return;
            }
        };
    let pinned_posts = PgPinnedPostsRepository::new(pool.clone());
    let posts = PgPostRepository::new(pool.clone());
    for actor_id in actor_ids {
        crate::atp::profile_recommit::recommit_bsky_profile(
            pool,
            atp_service,
            &pinned_posts,
            &posts,
            actor_id,
        )
        .await;
    }
}
