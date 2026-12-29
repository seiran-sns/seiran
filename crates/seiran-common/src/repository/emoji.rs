use crate::edit_diff::{Edit, EditConflict};
use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// `:shortcode:` 形式かどうかを判定し、妥当ならコロンを除いた shortcode を返す。
/// 許可する文字種は admin 絵文字登録（`shortcode`）バリデーションと揃える（英数字・アンダースコアのみ）。
/// ローカル送信（`handlers/notes/validation.rs`）と ATP 自己firehose再受信
/// （`seiran-atp-repo::firehose::handle_inbound_like_create`）の両方で、`reactions.content`
/// からカスタム絵文字の実在確認・画像URL解決が必要かどうかを判定するために使う共通ロジック。
pub fn parse_custom_emoji_shortcode(s: &str) -> Option<&str> {
    let inner = s.strip_prefix(':')?.strip_suffix(':')?;
    if inner.is_empty() || !inner.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return None;
    }
    Some(inner)
}

/// カスタム絵文字のショートコードとして登録できるか（英数字・アンダースコアのみ、1〜100文字）。
/// 本文中の `:shortcode:` 抽出（`extract_shortcode_candidates`）と同じ文字種に揃える。
/// 外れたものを登録すると、投稿本文から絶対に解決できない絵文字になる。長さは
/// `custom_emojis.shortcode` の `VARCHAR(100)` に合わせる。
pub fn is_valid_emoji_shortcode(shortcode: &str) -> bool {
    !shortcode.is_empty()
        && shortcode.chars().count() <= 100
        && shortcode.chars().all(|c| c.is_alphanumeric() || c == '_')
}

/// `:shortcode:` または `:shortcode@host:`（本家Misskey準拠、ローカルは `@.`）を分解する。
/// shortcode部分の文字種は `parse_custom_emoji_shortcode` と揃える。host部分はドメイン名字句
/// （英数字・`.`・`-`、ローカルを表す単独の `.` を含む）のみ許可する。
/// `@` が無ければ `(shortcode, None)`（ホスト情報なし＝レガシーデータ or Unicode文脈外）を返す。
pub fn parse_reaction_shortcode_and_host(s: &str) -> Option<(&str, Option<&str>)> {
    let inner = s.strip_prefix(':')?.strip_suffix(':')?;
    if inner.is_empty() {
        return None;
    }
    match inner.split_once('@') {
        Some((shortcode, host)) => {
            let shortcode_ok =
                !shortcode.is_empty() && shortcode.chars().all(|c| c.is_alphanumeric() || c == '_');
            let host_ok = !host.is_empty()
                && host
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '.' || c == '-');
            if !shortcode_ok || !host_ok {
                return None;
            }
            Some((shortcode, Some(host)))
        }
        None => {
            if !inner.chars().all(|c| c.is_alphanumeric() || c == '_') {
                return None;
            }
            Some((inner, None))
        }
    }
}

/// 「いいね」にあたるリアクション（Bsky の like・AP の `Like`・Mastodon のお気に入り）の保存形。
pub const HEART_REACTION: &str = "\u{2764}";

/// リアクションの Unicode 絵文字から異体字セレクタ（U+FE0F）を除き、`reactions.content` の
/// 正規形にする。U+FE0F は見た目の指定だけの不可視文字で、付けるかどうかは入力元の実装次第
/// なので、残すと同じ絵文字のリアクションが2つに分かれて数えられる。ZWJ で結合した絵文字は
/// Misskey と同じくそのまま返す（カスタム絵文字は U+FE0F を含まないので変わらない）。
pub fn normalize_reaction_content(content: &str) -> std::borrow::Cow<'_, str> {
    if content.contains('\u{fe0f}') && !content.contains('\u{200d}') {
        content.replace('\u{fe0f}', "").into()
    } else {
        content.into()
    }
}

/// DB保存用のローカルリアクション正規形（`:shortcode@.:`）を組み立てる。
pub fn format_local_reaction_content(shortcode: &str) -> String {
    format!(":{shortcode}@.:")
}

/// DB保存用のリモートリアクション正規形（`:shortcode@{host}:`）を組み立てる。
pub fn format_remote_reaction_content(shortcode: &str, host: &str) -> String {
    format!(":{shortcode}@{host}:")
}

/// 本文中に現れる `:shortcode:` 構文の候補を、出現順・重複なしで抽出する（コロンを除いた形）。
/// 実在確認は行わない（呼び出し元が `EmojiRepository::find_urls_by_shortcodes` 等で解決する）。
/// 文字種は `parse_custom_emoji_shortcode` と揃える（英数字・アンダースコアのみ）。
/// 本文にアンケート選択肢（`posts.poll`の`options[].name`）を改行区切りで連結する。
/// 選択肢中のショートコードも本文と同じ経路で絵文字マップに解決させるため。
pub fn with_poll_option_names(text: &str, poll: Option<&serde_json::Value>) -> String {
    let mut joined = text.to_owned();
    let options = poll.and_then(|p| p["options"].as_array());
    for name in options
        .into_iter()
        .flatten()
        .filter_map(|o| o["name"].as_str())
    {
        joined.push('\n');
        joined.push_str(name);
    }
    joined
}

pub fn extract_shortcode_candidates(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ':' {
            let start = i + 1;
            let mut j = start;
            while j < chars.len() && (chars[j].is_alphanumeric() || chars[j] == '_') {
                j += 1;
            }
            if j > start && j < chars.len() && chars[j] == ':' {
                let shortcode: String = chars[start..j].iter().collect();
                if seen.insert(shortcode.clone()) {
                    result.push(shortcode);
                }
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    result
}

/// `custom_emojis` テーブルの 1 行。
/// `url` は `list_all` のみ `media_files`/`storage_providers` を JOIN して解決する
/// （admin 一覧の画像プレビュー用）。`insert`/`update` は JOIN しないため常に `None`。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct EmojiRow {
    pub id: i64,
    pub shortcode: String,
    pub media_file_id: i64,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub license: Option<String>,
    pub created_at: DateTime<Utc>,
    pub url: Option<String>,
    /// 画像の実寸とプレースホルダ。`url` と同じく `list_all` のみ解決する。
    #[sqlx(default)]
    pub width: Option<i32>,
    #[sqlx(default)]
    pub height: Option<i32>,
    #[sqlx(default)]
    pub blurhash: Option<String>,
}

/// 管理画面でのカテゴリの改名。`from`・`to` は前後の空白を除いて比べる（画面が同じカテゴリと
/// してまとめて見せているため）。
pub struct CategoryRename<'a> {
    pub from: &'a str,
    pub to: &'a str,
    /// 画面がそのカテゴリに表示していた絵文字。別の画面でほかのカテゴリへ移されていないかを確かめる。
    pub emoji_ids: &'a [i64],
    /// `to` がすでにあるカテゴリでも、まとめてよいか。`false` なら衝突として扱う
    /// （まとめると元の分け方に戻せないため、画面の知らないカテゴリへは混ぜない）。
    pub merge: bool,
}

/// 管理画面での絵文字の編集。`None` の項目は変えない。`category`・`license` の未設定
/// （NULL）は空文字列と同じに扱う。`tags` は集合として、`license` は複数行のテキストとして
/// 3-way マージする。
pub struct EmojiEdit {
    pub category: Option<Edit<String>>,
    pub tags: Option<Edit<Vec<String>>>,
    pub license: Option<Edit<String>>,
}

#[async_trait]
pub trait EmojiRepository: Send + Sync {
    /// 全カスタム絵文字を ID 昇順で返す。
    async fn list_all(&self) -> Result<Vec<EmojiRow>, sqlx::Error>;

    /// 新規絵文字を登録する。shortcode の一意制約違反はそのまま `sqlx::Error` を返す
    /// （呼び出し側で `23505` を判定して `ApiError::Conflict` に変換する）。
    async fn insert(
        &self,
        id: i64,
        shortcode: &str,
        media_file_id: i64,
        category: Option<&str>,
        tags: &[String],
        license: Option<&str>,
    ) -> Result<EmojiRow, sqlx::Error>;

    /// 行をロックして category / tags / license の差分を当てる（`crate::edit_diff`）。
    /// 無ければ `Ok(Ok(None))`、当たらなければ何も変えず `Ok(Err(EditConflict))`。
    async fn update(
        &self,
        id: i64,
        edit: EmojiEdit,
    ) -> Result<Result<Option<EmojiRow>, EditConflict>, sqlx::Error>;

    /// カテゴリを改名し、変えた件数を返す。画面に表示していた絵文字の1つでも別の画面で
    /// ほかのカテゴリにされていたら、何も変えず `Ok(Err(EditConflict))`。画面の知らない間に
    /// `from` へ加わった絵文字は一緒に改名する（置いていくと古い名前のカテゴリが残るため）。
    async fn rename_category(
        &self,
        rename: CategoryRename<'_>,
    ) -> Result<Result<u64, EditConflict>, sqlx::Error>;

    /// 削除する。削除できたら true。
    async fn delete(&self, id: i64) -> Result<bool, sqlx::Error>;

    /// shortcode が既に登録済みかを返す（Misskey絵文字インポートの重複スキップ用）。
    async fn exists_by_shortcode(&self, shortcode: &str) -> Result<bool, sqlx::Error>;

    /// shortcode が未登録の場合のみ挿入する（`ON CONFLICT DO NOTHING`）。挿入できたら true。
    async fn insert_if_absent(
        &self,
        id: i64,
        shortcode: &str,
        media_file_id: i64,
        category: Option<&str>,
        tags: &[String],
        license: Option<&str>,
    ) -> Result<bool, sqlx::Error>;

    /// shortcode から画像 URL を解決する（カスタム絵文字リアクション用）。未登録なら `None`。
    async fn find_url_by_shortcode(&self, shortcode: &str) -> Result<Option<String>, sqlx::Error>;

    /// 複数の shortcode（コロンなし）に対応する画像 URL を一括解決する（本文中の
    /// カスタム絵文字を `emoji_map` へ書き込む際の N+1 回避用）。実在しない shortcode は
    /// 結果に含まれない。`(shortcode, url)` のペアを返す。
    async fn find_urls_by_shortcodes(
        &self,
        shortcodes: &[String],
    ) -> Result<Vec<(String, String)>, sqlx::Error>;
}

pub struct PgEmojiRepository {
    pool: PgPool,
}

impl PgEmojiRepository {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl EmojiRepository for PgEmojiRepository {
    async fn list_all(&self) -> Result<Vec<EmojiRow>, sqlx::Error> {
        sqlx::query_as::<_, EmojiRow>(
            "SELECT ce.id, ce.shortcode, ce.media_file_id, ce.category, ce.tags, ce.license, ce.created_at,
                    rtrim(sp.public_url, '/') || '/' || mf.storage_key AS url,
                    mf.width, mf.height, mf.blurhash
             FROM custom_emojis ce
             JOIN media_files mf ON mf.id = ce.media_file_id
             JOIN storage_providers sp ON sp.id = mf.storage_provider_id
             ORDER BY ce.id",
        )
        .fetch_all(&self.pool)
        .await
    }

    async fn insert(
        &self,
        id: i64,
        shortcode: &str,
        media_file_id: i64,
        category: Option<&str>,
        tags: &[String],
        license: Option<&str>,
    ) -> Result<EmojiRow, sqlx::Error> {
        sqlx::query_as::<_, EmojiRow>(
            "INSERT INTO custom_emojis (id, shortcode, media_file_id, category, tags, license)
             VALUES ($1, $2, $3, $4, $5, $6)
             RETURNING id, shortcode, media_file_id, category, tags, license, created_at, NULL::text AS url",
        )
        .bind(id)
        .bind(shortcode)
        .bind(media_file_id)
        .bind(category)
        .bind(tags)
        .bind(license)
        .fetch_one(&self.pool)
        .await
    }

    async fn update(
        &self,
        id: i64,
        edit: EmojiEdit,
    ) -> Result<Result<Option<EmojiRow>, EditConflict>, sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        let current: Option<(Option<String>, Vec<String>, Option<String>)> = sqlx::query_as(
            "SELECT category, tags, license FROM custom_emojis WHERE id = $1 FOR UPDATE",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((category, tags, license)) = current else {
            return Ok(Ok(None));
        };
        let optional = |edit: Option<Edit<String>>, current: Option<String>| match edit {
            None => Ok(current),
            Some(e) => e.apply_value(&current.unwrap_or_default()).map(Some),
        };
        let applied = (|| {
            Ok::<_, EditConflict>((
                // 空欄は登録時と同じく未設定（NULL）で持つ
                optional(edit.category, category)?.filter(|c| !c.is_empty()),
                // タグは集合として足した分・除いた分だけを当てる（衝突しない）
                match edit.tags {
                    None => tags,
                    Some(e) => e.apply_set(&tags),
                },
                // ライセンスは条文を貼る複数行のテキストなので 3-way マージ
                match edit.license {
                    None => license,
                    Some(e) => Some(e.apply_text(&license.unwrap_or_default())?),
                },
            ))
        })();
        let (category, tags, license) = match applied {
            Ok(v) => v,
            Err(conflict) => return Ok(Err(conflict)),
        };
        let row = sqlx::query_as::<_, EmojiRow>(
            "UPDATE custom_emojis
             SET category = $2, tags = $3, license = $4
             WHERE id = $1
             RETURNING id, shortcode, media_file_id, category, tags, license, created_at, NULL::text AS url",
        )
        .bind(id)
        .bind(category)
        .bind(tags)
        .bind(license)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(Ok(Some(row)))
    }

    async fn rename_category(
        &self,
        rename: CategoryRename<'_>,
    ) -> Result<Result<u64, EditConflict>, sqlx::Error> {
        let (from, to) = (rename.from.trim(), rename.to.trim());
        let mut tx = self.pool.begin().await?;
        // 同時に改名した2画面が行を逆順にロックしてデッドロックしないよう、id 順にロックする。
        let rows: Vec<(i64, Option<String>)> = sqlx::query_as(
            "SELECT id, category FROM custom_emojis
             WHERE id = ANY($1) OR btrim(category) = $2 OR btrim(category) = $3
             ORDER BY id
             FOR UPDATE",
        )
        .bind(rename.emoji_ids)
        .bind(from)
        .bind(to)
        .fetch_all(&mut *tx)
        .await?;

        let mut targets = Vec::new();
        for (id, category) in rows {
            let current = category.as_deref().unwrap_or_default().trim().to_owned();
            if rename.emoji_ids.contains(&id) || current == from {
                let edit = Edit::Change {
                    from: from.to_owned(),
                    to: to.to_owned(),
                };
                if edit.apply_value(&current).is_err() {
                    return Ok(Err(EditConflict));
                }
                targets.push(id);
            } else if !rename.merge {
                return Ok(Err(EditConflict));
            }
        }
        // 表示していた絵文字がすべて消えていたら、改名する相手がもう無い。
        if targets.is_empty() {
            return Ok(Err(EditConflict));
        }
        let result = sqlx::query("UPDATE custom_emojis SET category = $2 WHERE id = ANY($1)")
            .bind(&targets)
            .bind(to)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Ok(result.rows_affected()))
    }

    async fn delete(&self, id: i64) -> Result<bool, sqlx::Error> {
        let result = sqlx::query("DELETE FROM custom_emojis WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn exists_by_shortcode(&self, shortcode: &str) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM custom_emojis WHERE shortcode = $1)")
            .bind(shortcode)
            .fetch_one(&self.pool)
            .await
    }

    async fn insert_if_absent(
        &self,
        id: i64,
        shortcode: &str,
        media_file_id: i64,
        category: Option<&str>,
        tags: &[String],
        license: Option<&str>,
    ) -> Result<bool, sqlx::Error> {
        let result = sqlx::query(
            "INSERT INTO custom_emojis (id, shortcode, media_file_id, category, tags, license)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (shortcode) DO NOTHING",
        )
        .bind(id)
        .bind(shortcode)
        .bind(media_file_id)
        .bind(category)
        .bind(tags)
        .bind(license)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn find_url_by_shortcode(&self, shortcode: &str) -> Result<Option<String>, sqlx::Error> {
        sqlx::query_scalar(
            "SELECT rtrim(sp.public_url, '/') || '/' || mf.storage_key
             FROM custom_emojis ce
             JOIN media_files mf ON mf.id = ce.media_file_id
             JOIN storage_providers sp ON sp.id = mf.storage_provider_id
             WHERE ce.shortcode = $1",
        )
        .bind(shortcode)
        .fetch_optional(&self.pool)
        .await
    }

    async fn find_urls_by_shortcodes(
        &self,
        shortcodes: &[String],
    ) -> Result<Vec<(String, String)>, sqlx::Error> {
        if shortcodes.is_empty() {
            return Ok(Vec::new());
        }
        sqlx::query_as::<_, (String, String)>(
            "SELECT ce.shortcode, rtrim(sp.public_url, '/') || '/' || mf.storage_key AS url
             FROM custom_emojis ce
             JOIN media_files mf ON mf.id = ce.media_file_id
             JOIN storage_providers sp ON sp.id = mf.storage_provider_id
             WHERE ce.shortcode = ANY($1)",
        )
        .bind(shortcodes)
        .fetch_all(&self.pool)
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_shortcode_candidates_finds_single() {
        assert_eq!(
            extract_shortcode_candidates("絵文字 :igyo: です"),
            vec!["igyo"]
        );
    }

    #[test]
    fn extract_shortcode_candidates_finds_multiple_and_dedups() {
        assert_eq!(
            extract_shortcode_candidates(":a: text :b: more :a:"),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn extract_shortcode_candidates_ignores_lone_colon() {
        assert_eq!(
            extract_shortcode_candidates("time is 12:34, not an emoji"),
            Vec::<String>::new()
        );
    }

    #[test]
    fn extract_shortcode_candidates_ignores_non_word_chars_inside() {
        // '-'や'+'は許可文字種外なので、コロン間に含まれると候補として成立しない。
        assert_eq!(
            extract_shortcode_candidates(":not-valid: :also_valid_1:"),
            vec!["also_valid_1"]
        );
    }

    #[test]
    fn extract_shortcode_candidates_handles_adjacent_shortcodes() {
        assert_eq!(
            extract_shortcode_candidates(":a::b:"),
            vec!["a".to_string(), "b".to_string()]
        );
    }

    #[test]
    fn with_poll_option_names_makes_option_shortcodes_candidates() {
        let poll = serde_json::json!({"options": [{"name": ":a: yes"}, {"name": ":b:"}]});
        let joined = with_poll_option_names("本文 :c:", Some(&poll));
        assert_eq!(extract_shortcode_candidates(&joined), vec!["c", "a", "b"]);
        assert_eq!(with_poll_option_names("本文", None), "本文");
    }

    #[test]
    fn extract_shortcode_candidates_empty_text() {
        assert_eq!(extract_shortcode_candidates(""), Vec::<String>::new());
    }

    #[test]
    fn normalize_reaction_content_strips_variation_selector_except_zwj() {
        assert_eq!(
            normalize_reaction_content("\u{2764}\u{fe0f}"),
            HEART_REACTION
        );
        assert_eq!(normalize_reaction_content("1\u{fe0f}\u{20e3}"), "1\u{20e3}");
        let zwj = "\u{2764}\u{fe0f}\u{200d}\u{1f525}";
        assert_eq!(normalize_reaction_content(zwj), zwj);
        assert_eq!(normalize_reaction_content(":blob@.:"), ":blob@.:");
    }

    #[test]
    fn parse_reaction_shortcode_and_host_bare_shortcode() {
        assert_eq!(
            parse_reaction_shortcode_and_host(":blob_cat:"),
            Some(("blob_cat", None))
        );
    }

    #[test]
    fn parse_reaction_shortcode_and_host_local() {
        assert_eq!(
            parse_reaction_shortcode_and_host(":blob_cat@.:"),
            Some(("blob_cat", Some(".")))
        );
    }

    #[test]
    fn parse_reaction_shortcode_and_host_remote() {
        assert_eq!(
            parse_reaction_shortcode_and_host(":blob_cat@misskey.io:"),
            Some(("blob_cat", Some("misskey.io")))
        );
    }

    #[test]
    fn parse_reaction_shortcode_and_host_rejects_malformed() {
        assert_eq!(parse_reaction_shortcode_and_host(":blob_cat@:"), None);
        assert_eq!(parse_reaction_shortcode_and_host(":@host:"), None);
        assert_eq!(parse_reaction_shortcode_and_host(":not valid:"), None);
        assert_eq!(parse_reaction_shortcode_and_host("::"), None);
        assert_eq!(parse_reaction_shortcode_and_host("👍"), None);
    }

    #[test]
    fn format_reaction_content_roundtrips() {
        assert_eq!(format_local_reaction_content("blob_cat"), ":blob_cat@.:");
        assert_eq!(
            format_remote_reaction_content("blob_cat", "misskey.io"),
            ":blob_cat@misskey.io:"
        );
    }
}

/// 公開するカスタム絵文字（`/api/emojis`・`/api/meta`）。
#[derive(Debug, sqlx::FromRow)]
pub struct PublicEmojiRow {
    pub id: i64,
    pub shortcode: String,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub license: Option<String>,
    pub url: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub blurhash: Option<String>,
}

pub async fn list_public(pool: &sqlx::PgPool) -> Result<Vec<PublicEmojiRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT ce.id, ce.shortcode, ce.category, ce.tags, ce.license,
                rtrim(sp.public_url, '/') || '/' || mf.storage_key AS url,
                mf.width, mf.height, mf.blurhash
         FROM custom_emojis ce
         JOIN media_files mf ON mf.id = ce.media_file_id
         JOIN storage_providers sp ON sp.id = mf.storage_provider_id
         ORDER BY ce.id",
    )
    .fetch_all(pool)
    .await
}

/// エクスポート（Misskey形式ZIP）用の1行。画像の実体をストレージから読むための
/// `storage_provider_id`/`storage_key` を含む。
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct EmojiExportRow {
    pub id: i64,
    pub shortcode: String,
    pub category: Option<String>,
    pub tags: Vec<String>,
    pub license: Option<String>,
    pub created_at: DateTime<Utc>,
    pub mime_type: String,
    pub storage_provider_id: i64,
    pub storage_key: String,
    pub url: String,
}

/// 全カスタム絵文字をエクスポート用に ID 昇順で返す。
pub async fn list_for_export(pool: &PgPool) -> Result<Vec<EmojiExportRow>, sqlx::Error> {
    sqlx::query_as::<_, EmojiExportRow>(
        "SELECT ce.id, ce.shortcode, ce.category, ce.tags, ce.license, ce.created_at,
                mf.mime_type, mf.storage_provider_id, mf.storage_key,
                rtrim(sp.public_url, '/') || '/' || mf.storage_key AS url
         FROM custom_emojis ce
         JOIN media_files mf ON mf.id = ce.media_file_id
         JOIN storage_providers sp ON sp.id = mf.storage_provider_id
         ORDER BY ce.id",
    )
    .fetch_all(pool)
    .await
}
