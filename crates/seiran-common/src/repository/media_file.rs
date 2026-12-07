use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct MediaFile {
    pub id: i64,
    pub storage_provider_id: i64,
    pub sha256: String,
    pub blurhash: Option<String>,
    pub size: i64,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub mime_type: String,
    pub storage_key: String,
    pub duration_ms: Option<i32>,
    pub thumbnail_key: Option<String>,
    pub uploaded_by_actor_id: Option<i64>,
    pub created_at: DateTime<Utc>,
    /// アニメーション画像（GIF/APNG/WebPアニメ）由来かどうか。`storage::image::ImagePipeline`
    /// が `AnimatedPassthrough` を返した場合のみ `true`（静止画は再エンコードでアニメでない
    /// フォーマットへ確定するため常に `false`）。Bsky embed選択（#227）で「静止画」と
    /// 「アニメGIF」を区別するために使う。
    pub is_animated_image: bool,
    /// 最後に「アップロードされた」時刻（新規保存、または既存sha256一致による重複排除
    /// ヒット時の両方で更新される）。`run_media_gc` の生存判定はこちらを見る。`created_at`
    /// だけを見ていると、古い孤児ファイルが別ユーザーの再アップロードでID再利用された直後に
    /// GCが誤って削除してしまうレースがあった。
    pub last_uploaded_at: DateTime<Utc>,
}

/// `resolve_public_by_sha256` の戻り値。
pub struct ResolvedMediaFile {
    pub url: String,
    pub mime_type: String,
    pub is_animated_image: bool,
}

pub struct CreateMediaFile {
    pub id: i64,
    pub storage_provider_id: i64,
    pub sha256: String,
    pub blurhash: Option<String>,
    pub size: i64,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub mime_type: String,
    pub storage_key: String,
    pub duration_ms: Option<i32>,
    pub thumbnail_key: Option<String>,
    pub uploaded_by_actor_id: Option<i64>,
    pub is_animated_image: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum MediaFileError {
    #[error("DB エラー: {0}")]
    Db(#[from] sqlx::Error),
}

const SELECT_COLS: &str =
    "id, storage_provider_id, sha256, blurhash, size, width, height, mime_type, storage_key, duration_ms, thumbnail_key, uploaded_by_actor_id, created_at, is_animated_image, last_uploaded_at";

#[async_trait]
pub trait MediaFileRepository: Send + Sync {
    /// SHA-256 と blurhash が一致するファイルを返す（重複排除用）。
    async fn find_by_sha256_and_blurhash(
        &self,
        sha256: &str,
        blurhash: &str,
    ) -> Result<Option<MediaFile>, MediaFileError>;

    /// SHA-256 のみで一致するファイルを返す（重複排除用。`blurhash` が概念上
    /// 存在しない音声ファイル向け。`blurhash IS NULL` の行のみが対象）。
    async fn find_by_sha256(&self, sha256: &str) -> Result<Option<MediaFile>, MediaFileError>;

    async fn find_by_id(&self, id: i64) -> Result<Option<MediaFile>, MediaFileError>;

    /// SHA-256 から公開URL・MIMEタイプ・アニメーション画像かどうかを解決する
    /// （`/api/site-icon/:sha256/:size` 用。`storage_providers.public_url` と
    /// `media_files.storage_key` を結合して公開URLを組み立てる）。
    async fn resolve_public_by_sha256(
        &self,
        sha256: &str,
    ) -> Result<Option<ResolvedMediaFile>, MediaFileError>;

    /// `(sha256, blurhash)` が既存ならその行の `last_uploaded_at` を更新して返し
    /// （戻り値の `bool` は `false`）、無ければ新規に挿入する（`bool` は `true`）。
    /// 単一の `INSERT ... ON CONFLICT ... DO UPDATE` 文で完結するアトミックな
    /// upsert（`media_files_sha256_blurhash_key` は `NULLS NOT DISTINCT` なので
    /// `blurhash = NULL` の行同士も衝突として扱われる）。
    ///
    /// 呼び出し元がアップロード直前に重複排除の事前チェック（`find_by_sha256*`）を
    /// 行っていても、その確認からこの呼び出しまでの間に別のリクエストが同じ内容を
    /// 先に登録してしまう競合は起こりうる。このメソッドがその競合を安全に吸収する
    /// 最終防衛線であり、「事前チェックで無かったのでアップロード直後に新規登録した
    /// つもりが、実は既存行に統合された」場合でも `last_uploaded_at` の更新漏れが
    /// 起きない（更新漏れがあると、登録した直後に孤立ファイルGCへ拾われて削除される
    /// レースになる）。
    async fn upsert(&self, req: CreateMediaFile) -> Result<(MediaFile, bool), MediaFileError>;

    /// 重複排除で既存行を再利用した際に `last_uploaded_at` を現在時刻へ更新する
    /// （`run_media_gc` の生存判定をこの再利用も「使われている」とみなせるようにする）。
    /// `upsert` と異なり新規挿入は行わない軽量パス（アップロード事前チェックの
    /// SELECTが既存行を見つけ、S3への保存自体をスキップできる場合に使う）。
    async fn touch_last_uploaded_at(&self, id: i64) -> Result<(), MediaFileError>;

    /// アップロード者（アクターID）の持ち物を新しい順に取得する
    /// （Misskey 互換 `POST /api/drive/files` 用、`notifications.list` と同じ
    /// カーソルページネーション規約）。
    async fn list_by_uploader(
        &self,
        actor_id: i64,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
    ) -> Result<Vec<MediaFile>, MediaFileError>;
}

pub struct PgMediaFileRepository {
    pool: PgPool,
}

impl PgMediaFileRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl MediaFileRepository for PgMediaFileRepository {
    async fn find_by_sha256_and_blurhash(
        &self,
        sha256: &str,
        blurhash: &str,
    ) -> Result<Option<MediaFile>, MediaFileError> {
        let row = sqlx::query_as::<_, MediaFile>(sqlx::AssertSqlSafe(format!(
            "SELECT {SELECT_COLS} FROM media_files WHERE sha256 = $1 AND blurhash = $2 LIMIT 1"
        )))
        .bind(sha256)
        .bind(blurhash)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    async fn find_by_sha256(&self, sha256: &str) -> Result<Option<MediaFile>, MediaFileError> {
        let row = sqlx::query_as::<_, MediaFile>(sqlx::AssertSqlSafe(format!(
            "SELECT {SELECT_COLS} FROM media_files WHERE sha256 = $1 AND blurhash IS NULL LIMIT 1"
        )))
        .bind(sha256)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    async fn find_by_id(&self, id: i64) -> Result<Option<MediaFile>, MediaFileError> {
        let row = sqlx::query_as::<_, MediaFile>(sqlx::AssertSqlSafe(format!(
            "SELECT {SELECT_COLS} FROM media_files WHERE id = $1"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    async fn resolve_public_by_sha256(
        &self,
        sha256: &str,
    ) -> Result<Option<ResolvedMediaFile>, MediaFileError> {
        let row: Option<(String, String, String, bool)> = sqlx::query_as(
            "SELECT sp.public_url, mf.storage_key, mf.mime_type, mf.is_animated_image \
             FROM media_files mf \
             JOIN storage_providers sp ON sp.id = mf.storage_provider_id \
             WHERE mf.sha256 = $1 \
             ORDER BY mf.id LIMIT 1",
        )
        .bind(sha256)
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.map(
            |(public_url, storage_key, mime_type, is_animated_image)| ResolvedMediaFile {
                url: format!("{}/{}", public_url.trim_end_matches('/'), storage_key),
                mime_type,
                is_animated_image,
            },
        ))
    }

    async fn upsert(&self, req: CreateMediaFile) -> Result<(MediaFile, bool), MediaFileError> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO media_files \
             (id, storage_provider_id, sha256, blurhash, size, width, height, mime_type, storage_key, duration_ms, thumbnail_key, uploaded_by_actor_id, is_animated_image) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13) \
             ON CONFLICT (sha256, blurhash) DO UPDATE SET last_uploaded_at = now() \
             RETURNING {SELECT_COLS}, (xmax = 0) AS inserted"
        )))
        .bind(req.id)
        .bind(req.storage_provider_id)
        .bind(req.sha256)
        .bind(req.blurhash)
        .bind(req.size)
        .bind(req.width)
        .bind(req.height)
        .bind(req.mime_type)
        .bind(req.storage_key)
        .bind(req.duration_ms)
        .bind(req.thumbnail_key)
        .bind(req.uploaded_by_actor_id)
        .bind(req.is_animated_image)
        .fetch_one(&self.pool)
        .await?;

        let inserted: bool = row.try_get("inserted")?;
        let file = MediaFile {
            id: row.try_get("id")?,
            storage_provider_id: row.try_get("storage_provider_id")?,
            sha256: row.try_get("sha256")?,
            blurhash: row.try_get("blurhash")?,
            size: row.try_get("size")?,
            width: row.try_get("width")?,
            height: row.try_get("height")?,
            mime_type: row.try_get("mime_type")?,
            storage_key: row.try_get("storage_key")?,
            duration_ms: row.try_get("duration_ms")?,
            thumbnail_key: row.try_get("thumbnail_key")?,
            uploaded_by_actor_id: row.try_get("uploaded_by_actor_id")?,
            created_at: row.try_get("created_at")?,
            is_animated_image: row.try_get("is_animated_image")?,
            last_uploaded_at: row.try_get("last_uploaded_at")?,
        };
        Ok((file, inserted))
    }

    async fn touch_last_uploaded_at(&self, id: i64) -> Result<(), MediaFileError> {
        sqlx::query("UPDATE media_files SET last_uploaded_at = now() WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_by_uploader(
        &self,
        actor_id: i64,
        limit: i64,
        until_id: Option<i64>,
        since_id: Option<i64>,
    ) -> Result<Vec<MediaFile>, MediaFileError> {
        let rows = sqlx::query_as::<_, MediaFile>(sqlx::AssertSqlSafe(format!(
            "SELECT {SELECT_COLS} FROM media_files
             WHERE uploaded_by_actor_id = $1
               AND id < COALESCE($2::bigint, 9223372036854775807)
               AND id > COALESCE($3::bigint, 0)
             ORDER BY id DESC LIMIT $4"
        )))
        .bind(actor_id)
        .bind(until_id)
        .bind(since_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }
}

/// Bsky embed 候補の分類に使う `media_files` の列（`resolve_bsky_embed`）。
#[derive(Debug, sqlx::FromRow)]
pub struct EmbedCandidateRow {
    pub id: i64,
    pub sha256: String,
    pub size: i64,
    pub mime_type: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub is_animated_image: bool,
    pub bsky_video_cid: Option<String>,
    pub bsky_video_status: Option<String>,
    pub bsky_video_size: Option<i64>,
}

/// 投稿の添付（`media_files` のあるもの）を `position` 順に返す。
pub async fn post_embed_candidates(
    pool: &sqlx::PgPool,
    post_id: i64,
) -> Result<Vec<EmbedCandidateRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT mf.id, mf.sha256, mf.size, mf.mime_type, mf.width, mf.height, mf.is_animated_image, \
                mf.bsky_video_cid, mf.bsky_video_status, mf.bsky_video_size \
         FROM post_attachments pa JOIN media_files mf ON mf.id = pa.media_file_id \
         WHERE pa.post_id = $1 ORDER BY pa.position",
    )
    .bind(post_id)
    .fetch_all(pool)
    .await
}

/// 利用者がドライブのファイルに付けた NSFW 指定（Misskey 互換 API の `isSensitive`）を
/// 付ける・外す。投稿の作成で添付ごとの指定が送られなかったときにだけ読まれる預け先で、
/// 投稿済みの添付には影響しない。
pub async fn set_drive_sensitive(
    pool: &sqlx::PgPool,
    actor_id: i64,
    media_file_id: i64,
    is_sensitive: bool,
) -> Result<(), sqlx::Error> {
    let sql = if is_sensitive {
        "INSERT INTO drive_file_sensitivity (actor_id, media_file_id) VALUES ($1, $2)
         ON CONFLICT DO NOTHING"
    } else {
        "DELETE FROM drive_file_sensitivity WHERE actor_id = $1 AND media_file_id = $2"
    };
    sqlx::query(sql)
        .bind(actor_id)
        .bind(media_file_id)
        .execute(pool)
        .await
        .map(|_| ())
}

/// `ids` のうち、利用者がドライブで NSFW 指定しているもの。
pub async fn drive_sensitive_ids(
    pool: &sqlx::PgPool,
    actor_id: i64,
    ids: &[i64],
) -> Result<Vec<i64>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_scalar(
        "SELECT media_file_id FROM drive_file_sensitivity
         WHERE actor_id = $1 AND media_file_id = ANY($2)",
    )
    .bind(actor_id)
    .bind(ids)
    .fetch_all(pool)
    .await
}

/// `ids` の順序を保って返す。
pub async fn embed_candidates(
    pool: &sqlx::PgPool,
    ids: &[i64],
) -> Result<Vec<EmbedCandidateRow>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(
        "SELECT id, sha256, size, mime_type, width, height, is_animated_image, \
                bsky_video_cid, bsky_video_status, bsky_video_size \
         FROM media_files WHERE id = ANY($1) ORDER BY array_position($1, id)",
    )
    .bind(ids)
    .fetch_all(pool)
    .await
}

/// `actor_id` が Bsky 動画パイプラインに提出して完了待ちのメディアを持つか。
pub async fn has_pending_bsky_video(
    pool: &sqlx::PgPool,
    actor_id: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM media_files WHERE uploaded_by_actor_id = $1 AND bsky_video_status = 'pending')",
    )
    .bind(actor_id)
    .fetch_one(pool)
    .await
}

/// `actor_id` がアップロードした、`sha256` のメディアの id。
pub async fn find_id_by_sha256_and_uploader(
    pool: &sqlx::PgPool,
    sha256: &str,
    actor_id: i64,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM media_files WHERE sha256 = $1 AND uploaded_by_actor_id = $2 LIMIT 1",
    )
    .bind(sha256)
    .bind(actor_id)
    .fetch_optional(pool)
    .await
}

/// `sha256` のメディアの `(mime_type, 公開URL)`（`getBlob` のリダイレクト先）。
pub async fn public_location_by_sha256(
    pool: &sqlx::PgPool,
    sha256: &str,
) -> Result<Option<(String, String)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT mf.mime_type, rtrim(sp.public_url, '/') || '/' || mf.storage_key
         FROM media_files mf
         JOIN storage_providers sp ON sp.id = mf.storage_provider_id
         WHERE mf.sha256 = $1
         LIMIT 1",
    )
    .bind(sha256)
    .fetch_optional(pool)
    .await
}

pub async fn bsky_video_status(
    pool: &sqlx::PgPool,
    id: i64,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<String>>(
        "SELECT bsky_video_status FROM media_files WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map(Option::flatten)
}

/// Bsky 動画パイプラインへ提出したことを記録する。
pub async fn mark_bsky_video_pending(
    pool: &sqlx::PgPool,
    id: i64,
    job_id: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE media_files SET bsky_video_job_id = $1, bsky_video_status = 'pending' WHERE id = $2",
    )
    .bind(job_id)
    .bind(id)
    .execute(pool)
    .await
    .map(|_| ())
}

pub async fn mark_bsky_video_failed(pool: &sqlx::PgPool, id: i64) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE media_files SET bsky_video_status = 'failed' WHERE id = $1")
        .bind(id)
        .execute(pool)
        .await
        .map(|_| ())
}

/// Bluesky 動画処理ジョブのポーリングに要る情報（投稿者の DID・署名鍵）。
#[derive(sqlx::FromRow)]
pub struct BskyVideoPollRow {
    pub bsky_video_job_id: Option<String>,
    pub at_did: Option<String>,
    pub at_signing_key_pem: Option<String>,
}

pub async fn bsky_video_poll_material(
    pool: &sqlx::PgPool,
    id: i64,
) -> Result<Option<BskyVideoPollRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT mf.bsky_video_job_id, a.at_did, a.at_signing_key_pem
         FROM media_files mf
         JOIN actors a ON a.id = mf.uploaded_by_actor_id
         WHERE mf.id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// `size` はトランスコード後のバイト数（`media_files.size` はアップロード時の原本）。
pub async fn mark_bsky_video_ready(
    pool: &sqlx::PgPool,
    id: i64,
    cid: &str,
    size: Option<i64>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE media_files SET bsky_video_cid = $1, bsky_video_status = 'ready', bsky_video_size = $2 WHERE id = $3",
    )
    .bind(cid)
    .bind(size)
    .bind(id)
    .execute(pool)
    .await
    .map(|_| ())
}

/// 動画の Bluesky 側処理状況と、`app.bsky.embed.video` の組み立てに要る値。
#[derive(sqlx::FromRow)]
pub struct BskyVideoEmbedRow {
    pub mime_type: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub bsky_video_cid: Option<String>,
    pub bsky_video_status: Option<String>,
    pub bsky_video_size: Option<i64>,
    pub size: i64,
    pub created_at: DateTime<Utc>,
}

pub async fn bsky_video_embed_material(
    pool: &sqlx::PgPool,
    id: i64,
) -> Result<Option<BskyVideoEmbedRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT mime_type, width, height, bsky_video_cid, bsky_video_status, bsky_video_size, size, created_at
         FROM media_files WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}
