//! リモートサーバー由来のカスタム絵文字カタログ（`remote_emojis`）(#73)。
//!
//! AP受信（投稿本文・表示名・絵文字リアクション）で見つけたカスタム絵文字を
//! `upsert_seen` で記録し、管理画面の「リモート」タブ一覧・NoteCard右クリック
//! インポート導線の両方から参照される。

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;

use super::user::escape_like;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct RemoteEmojiRow {
    pub id: i64,
    pub shortcode: String,
    pub domain: String,
    pub image_url: String,
    pub tags: Vec<String>,
    pub license: Option<String>,
    pub first_seen_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
}

/// [`RemoteEmojiRepository::list_by_id`] の条件（Misskey の `sinceId`/`untilId`/`limit` 規約）。
#[derive(Debug, Clone, Default)]
pub struct RemoteEmojiIdPage<'a> {
    /// `shortcode`・タグの部分一致（空白区切りの単語は AND）。
    pub keyword: Option<&'a str>,
    /// ドメインの完全一致（大文字小文字は区別しない）。
    pub host: Option<&'a str>,
    pub since_id: Option<i64>,
    pub until_id: Option<i64>,
    pub limit: i64,
}

/// `keyword` を空白（全角スペースを含む）で単語に分け、それぞれを部分一致の `ILIKE` パターンに
/// する。すべての単語に一致する行だけを返すために使い、空配列なら絞り込まない。shortcode には `_` が多いので、
/// ワイルドカードとして働かないようエスケープする。
fn word_patterns(keyword: Option<&str>) -> Vec<String> {
    keyword
        .unwrap_or_default()
        .split_whitespace()
        .map(|word| format!("%{}%", escape_like(word)))
        .collect()
}

#[async_trait]
pub trait RemoteEmojiRepository: Send + Sync {
    /// `shortcode`・タグの部分一致（空白区切りの単語は AND）で絞り込み（`None` なら絞らない）、直近に見つかったもの順
    /// （`last_seen_at`・`id` 降順）に最大 `limit` 件返す。`until` は前ページ末尾の
    /// `(last_seen_at, id)`。カタログは数万件になるので全件は返さない。
    async fn list_recent(
        &self,
        keyword: Option<&str>,
        until: Option<(DateTime<Utc>, i64)>,
        limit: i64,
    ) -> Result<Vec<RemoteEmojiRow>, sqlx::Error>;

    /// `id` でページングした一覧を返す。既定は新しい順で、`since_id` だけ指定されたときは
    /// その直後から古い順。
    async fn list_by_id(
        &self,
        page: RemoteEmojiIdPage<'_>,
    ) -> Result<Vec<RemoteEmojiRow>, sqlx::Error>;

    /// 投稿やリアクションに表示中の絵文字に対応するカタログの行を返す。画像 URL の一致を優先し、
    /// 無ければ `domain` の同名の絵文字（画像が差し替わったもの）を返す。同じ画像が複数の
    /// ドメインで見つかっているときは、ライセンスの分かっている行を優先する。
    async fn find_displayed(
        &self,
        shortcode: &str,
        image_url: &str,
        domain: Option<&str>,
    ) -> Result<Option<RemoteEmojiRow>, sqlx::Error>;

    /// AP受信で見つけたカスタム絵文字を記録する（`shortcode`+`domain` で upsert）。
    /// 既存行があれば `image_url`/`last_seen_at` を更新し、`license` は既知の値を保持する
    /// （AP標準の Emoji タグにライセンス情報は乗らないため通常 `None` のまま）。
    async fn upsert_seen(
        &self,
        shortcode: &str,
        domain: &str,
        image_url: &str,
        tags: &[String],
        license: Option<&str>,
    ) -> Result<(), sqlx::Error>;

    /// 指定ドメインの複数shortcode（コロンなし）に対応する画像URLを一括解決する。
    /// AP Note の `tag` 配列にEmoji要素が欠落していた場合の、本文再スキャンによる
    /// フォールバック解決（同一ドメインで過去に見た絵文字カタログを頼る）用。
    async fn find_urls_by_shortcodes(
        &self,
        domain: &str,
        shortcodes: &[String],
    ) -> Result<Vec<(String, String)>, sqlx::Error>;
}

pub struct PgRemoteEmojiRepository {
    pool: PgPool,
}

impl PgRemoteEmojiRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl RemoteEmojiRepository for PgRemoteEmojiRepository {
    async fn list_recent(
        &self,
        keyword: Option<&str>,
        until: Option<(DateTime<Utc>, i64)>,
        limit: i64,
    ) -> Result<Vec<RemoteEmojiRow>, sqlx::Error> {
        sqlx::query_as::<_, RemoteEmojiRow>(
            "SELECT id, shortcode, domain, image_url, tags, license, first_seen_at, last_seen_at
             FROM remote_emojis
             WHERE NOT EXISTS (
                       SELECT 1 FROM unnest($1::text[]) AS word(pattern)
                       WHERE NOT (shortcode ILIKE word.pattern
                                  OR EXISTS (SELECT 1 FROM unnest(tags) AS tag
                                             WHERE tag ILIKE word.pattern)))
               AND ($2::timestamptz IS NULL OR (last_seen_at, id) < ($2, $3::bigint))
             ORDER BY last_seen_at DESC, id DESC
             LIMIT $4",
        )
        .bind(word_patterns(keyword))
        .bind(until.map(|(at, _)| at))
        .bind(until.map(|(_, id)| id))
        .bind(limit)
        .fetch_all(&self.pool)
        .await
    }

    async fn list_by_id(
        &self,
        page: RemoteEmojiIdPage<'_>,
    ) -> Result<Vec<RemoteEmojiRow>, sqlx::Error> {
        let oldest_first = page.since_id.is_some() && page.until_id.is_none();
        sqlx::query_as::<_, RemoteEmojiRow>(
            "SELECT id, shortcode, domain, image_url, tags, license, first_seen_at, last_seen_at
             FROM remote_emojis
             WHERE NOT EXISTS (
                       SELECT 1 FROM unnest($1::text[]) AS word(pattern)
                       WHERE NOT (shortcode ILIKE word.pattern
                                  OR EXISTS (SELECT 1 FROM unnest(tags) AS tag
                                             WHERE tag ILIKE word.pattern)))
               AND ($2::text IS NULL OR LOWER(domain) = LOWER($2))
               AND id > COALESCE($3::bigint, 0)
               AND id < COALESCE($4::bigint, 9223372036854775807)
             ORDER BY CASE WHEN $5 THEN id END ASC, id DESC
             LIMIT $6",
        )
        .bind(word_patterns(page.keyword))
        .bind(page.host)
        .bind(page.since_id)
        .bind(page.until_id)
        .bind(oldest_first)
        .bind(page.limit)
        .fetch_all(&self.pool)
        .await
    }

    async fn find_displayed(
        &self,
        shortcode: &str,
        image_url: &str,
        domain: Option<&str>,
    ) -> Result<Option<RemoteEmojiRow>, sqlx::Error> {
        sqlx::query_as::<_, RemoteEmojiRow>(
            "SELECT id, shortcode, domain, image_url, tags, license, first_seen_at, last_seen_at
             FROM remote_emojis
             WHERE shortcode = $1 AND (image_url = $2 OR domain = $3)
             ORDER BY image_url = $2 DESC, license IS NOT NULL DESC, last_seen_at DESC
             LIMIT 1",
        )
        .bind(shortcode)
        .bind(image_url)
        .bind(domain)
        .fetch_optional(&self.pool)
        .await
    }

    async fn upsert_seen(
        &self,
        shortcode: &str,
        domain: &str,
        image_url: &str,
        tags: &[String],
        license: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        let now = Utc::now();
        let id = crate::generate_snowflake_id(now);
        sqlx::query(
            "INSERT INTO remote_emojis (id, shortcode, domain, image_url, tags, license, first_seen_at, last_seen_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $7)
             ON CONFLICT (shortcode, domain) DO UPDATE
                 SET image_url = excluded.image_url,
                     tags = CASE WHEN cardinality(excluded.tags) > 0 THEN excluded.tags ELSE remote_emojis.tags END,
                     license = COALESCE(excluded.license, remote_emojis.license),
                     last_seen_at = excluded.last_seen_at",
        )
        .bind(id)
        .bind(shortcode)
        .bind(domain)
        .bind(image_url)
        .bind(tags)
        .bind(license)
        .bind(now)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn find_urls_by_shortcodes(
        &self,
        domain: &str,
        shortcodes: &[String],
    ) -> Result<Vec<(String, String)>, sqlx::Error> {
        if shortcodes.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as::<_, (String, String)>(
            "SELECT shortcode, image_url FROM remote_emojis WHERE domain = $1 AND shortcode = ANY($2)",
        )
        .bind(domain)
        .bind(shortcodes)
        .fetch_all(&self.pool)
        .await
    }
}
