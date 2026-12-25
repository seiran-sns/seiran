//! 投稿の編集の反映と、過去の版（`post_versions`）の読み書き。

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgPool};

use crate::repository::post_extras::{
    apply_post_extras, NewLinkCardInput, NewRemoteAttachment, PostExtras,
};
use crate::seiran_post::SeiranPostVersion;

/// 1投稿について残す過去の版の上限（最初の版は必ず残す）。Fedi の編集には回数の制限が無いので、
/// 自動更新される投稿（天気 bot 等）が際限なく溜まらないようにする。
const MAX_STORED_VERSIONS: i32 = 20;

/// 投稿の編集1回分（`apply_post_edit` の入力）。
pub struct PostEdit<'a> {
    pub edited_at: DateTime<Utc>,
    pub text: EditedText<'a>,
    pub scope: EditScope<'a>,
}

#[derive(Clone, Copy)]
pub struct EditedText<'a> {
    pub body: &'a str,
    pub content_html: Option<&'a str>,
    pub emoji_map: &'a serde_json::Value,
    /// `None` なら変えない。
    pub mention_facets: Option<&'a serde_json::Value>,
}

/// 本文以外に編集で変わる範囲。プロトコルによって違う。
pub enum EditScope<'a> {
    /// AP は添付・アンケート・引用まで差し替えられる。
    Fedi(FediEdit<'a>),
    /// Bluesky は本文・言語・alt・閲覧注意ラベルの追加だけ。
    Bsky {
        at_cid: &'a str,
        /// 閲覧注意ラベルが付いている（添付すべてを NSFW 指定にする）。
        mark_sensitive: bool,
    },
    /// 他 seiran の投稿（`seiranPost`）は本文だけ。過去の版は、元サーバーが示した `history` で
    /// 丸ごと置き換える（途中の版を受け取り損ねていても揃う）。
    Seiran { history: &'a [SeiranPostVersion] },
    /// 自分の投稿は本文だけ、1回だけ（2回目は `Ignored`）。
    Own,
}

pub struct FediEdit<'a> {
    pub content_warning: Option<&'a str>,
    pub poll: Option<&'a serde_json::Value>,
    pub quote_uri: Option<&'a str>,
    pub quote_of_post_id: Option<i64>,
    pub quote_of_ap_uri: Option<&'a str>,
    pub quote_of_ref_status: Option<&'a str>,
    pub attachments: &'a [NewRemoteAttachment],
    /// 送信側が申告した URL カード（`seiranPost`）。空なら呼び出し元が取り直す。
    pub link_cards: &'a [NewLinkCardInput],
}

#[derive(Debug, PartialEq, Eq)]
pub enum PostEditOutcome {
    /// 反映した。`body_changed` なら URL カードは消してあるので、取り直しが要る。
    Applied { body_changed: bool },
    /// 表示内容は変わらない（両プロトコルから同じ編集が届いた場合など）。
    Unchanged,
    /// `at_cid` だけを新しい版へ進めた（内容は元サーバーから取る投稿、`advance_at_cid`）。
    CidAdvanced,
    /// 対象が無い・削除済み・既により新しい編集を反映済み。
    Ignored,
}

/// `post_versions.attachments` の1件。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, sqlx::FromRow)]
pub struct StoredAttachment {
    pub url: String,
    pub mime_type: Option<String>,
    pub thumbnail_url: Option<String>,
    pub is_sensitive: bool,
    pub is_gif: bool,
}

impl From<&NewRemoteAttachment> for StoredAttachment {
    fn from(a: &NewRemoteAttachment) -> Self {
        Self {
            url: a.url.clone(),
            mime_type: a.mime_type.clone(),
            thumbnail_url: a.thumbnail_url.clone(),
            is_sensitive: a.is_sensitive,
            is_gif: a.is_gif,
        }
    }
}

#[derive(sqlx::FromRow)]
struct CurrentPost {
    body: String,
    content_html: Option<String>,
    content_warning: Option<String>,
    emoji_map: Option<serde_json::Value>,
    mention_facets: Option<serde_json::Value>,
    poll: Option<serde_json::Value>,
    quote_of_post_id: Option<i64>,
    quote_of_ap_uri: Option<String>,
    quote_of_ref_status: Option<String>,
    at_cid: Option<String>,
    created_at: DateTime<Utc>,
    edited_at: Option<DateTime<Utc>>,
}

/// 票数を除いたアンケートの中身（選択肢・複数選択可否）。これが変わると既存の票は意味を失う。
fn poll_choices(poll: Option<&serde_json::Value>) -> Option<(bool, Vec<&str>)> {
    let poll = poll?;
    let names = poll["options"]
        .as_array()?
        .iter()
        .filter_map(|o| o["name"].as_str())
        .collect();
    Some((poll["multiple"].as_bool().unwrap_or(false), names))
}

/// 現在の内容になった日時（編集されていなければ投稿日時）。投稿が無い・削除済みなら `None`。
pub async fn current_version_at(
    pool: &PgPool,
    post_id: i64,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT COALESCE(edited_at, created_at) FROM posts WHERE id = $1 AND deleted_at IS NULL",
    )
    .bind(post_id)
    .fetch_optional(pool)
    .await
}

/// `at_cid` を新しい版へ進める。既にその版なら `false`。
pub async fn advance_at_cid(
    pool: &PgPool,
    post_id: i64,
    at_cid: &str,
) -> Result<bool, sqlx::Error> {
    sqlx::query(
        "UPDATE posts SET at_cid = $2
         WHERE id = $1 AND deleted_at IS NULL AND at_cid IS DISTINCT FROM $2",
    )
    .bind(post_id)
    .bind(at_cid)
    .execute(pool)
    .await
    .map(|r| r.rows_affected() > 0)
}

/// 編集を反映し、それまでの内容を `post_versions` に残す。
///
/// 対象行をロックした1トランザクションで行う。同じ投稿への編集が並行して届いても、古い編集が
/// 新しい編集を上書きしない（`edited_at` の新しいものだけを反映する）。
pub async fn apply_post_edit(
    pool: &PgPool,
    post_id: i64,
    edit: &PostEdit<'_>,
) -> Result<PostEditOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let outcome = apply_post_edit_in(&mut tx, post_id, edit).await?;
    tx.commit().await?;
    Ok(outcome)
}

/// 自分の投稿を編集するときに要る情報。
#[derive(Debug, sqlx::FromRow)]
pub struct OwnPostForEdit {
    pub actor_id: i64,
    pub body: String,
    pub content_warning: Option<String>,
    pub mention_facets: Option<serde_json::Value>,
    pub poll: Option<serde_json::Value>,
    pub visibility: String,
    pub is_repost: bool,
    pub deliver_fedi: bool,
    pub created_at: DateTime<Utc>,
    pub edited_at: Option<DateTime<Utc>>,
    pub at_rkey: Option<String>,
    pub at_cid: Option<String>,
    /// Bluesky へ流す投稿なのに、まだレコードをコミットしていない（動画の変換待ちなど）。
    pub bsky_commit_pending: bool,
}

/// ローカルの投稿だけを返す（リモート・削除済みは `None`）。
pub async fn own_post_for_edit(
    pool: &PgPool,
    post_id: i64,
) -> Result<Option<OwnPostForEdit>, sqlx::Error> {
    sqlx::query_as(
        "SELECT p.actor_id, p.body, p.content_warning, p.mention_facets, p.poll,
                p.visibility::text AS visibility,
                (p.repost_of_post_id IS NOT NULL OR p.repost_of_ap_uri IS NOT NULL) AS is_repost,
                p.deliver_fedi, p.created_at, p.edited_at, p.at_rkey, p.at_cid,
                (a.at_did IS NOT NULL
                 AND ((p.deliver_bsky AND p.at_uri IS NULL)
                      OR (p.at_uri IS NOT NULL AND a.atp_activation_pending))) AS bsky_commit_pending
         FROM posts p JOIN actors a ON a.id = p.actor_id
         WHERE p.id = $1 AND p.deleted_at IS NULL AND a.actor_type = 'local'",
    )
    .bind(post_id)
    .fetch_optional(pool)
    .await
}

/// [`apply_post_edit`] を、呼び出し元のトランザクションの中で行う。
pub(crate) async fn apply_post_edit_in(
    tx: &mut PgConnection,
    post_id: i64,
    edit: &PostEdit<'_>,
) -> Result<PostEditOutcome, sqlx::Error> {
    let Some(current): Option<CurrentPost> = sqlx::query_as(
        "SELECT body, content_html, content_warning, emoji_map, mention_facets, poll,
                quote_of_post_id, quote_of_ap_uri,
                quote_of_ref_status::text AS quote_of_ref_status, at_cid, created_at, edited_at
         FROM posts WHERE id = $1 AND deleted_at IS NULL
         FOR UPDATE",
    )
    .bind(post_id)
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Ok(PostEditOutcome::Ignored);
    };

    // Bluesky の版は CID で見分けられる。以後の引用・返信・いいねが新しい版を指すよう、内容が
    // 変わらない場合（言語だけの編集など）や、AP から先に同じ編集を反映済みの場合も CID は進める。
    if let EditScope::Bsky { at_cid, .. } = &edit.scope {
        if current.at_cid.as_deref() == Some(*at_cid) {
            return Ok(PostEditOutcome::Unchanged);
        }
        sqlx::query("UPDATE posts SET at_cid = $2 WHERE id = $1")
            .bind(post_id)
            .bind(at_cid)
            .execute(&mut *tx)
            .await?;
    }
    let own = matches!(edit.scope, EditScope::Own);
    if current
        .edited_at
        .is_some_and(|at| own || at >= edit.edited_at)
    {
        // 初めて取り込んだ時点で編集済みだった投稿は、本文が最新でも過去の版がまだ無い。
        if let EditScope::Seiran { history } = &edit.scope {
            if current.edited_at == Some(edit.edited_at) && !history.is_empty() {
                let attachments = current_attachments(tx, post_id).await?;
                replace_versions(tx, post_id, &current, &attachments, edit, history).await?;
            }
        }
        return Ok(PostEditOutcome::Ignored);
    }

    let attachments = current_attachments(tx, post_id).await?;
    let new_attachments: Option<Vec<StoredAttachment>> = match &edit.scope {
        EditScope::Fedi(fedi) => Some(fedi.attachments.iter().map(Into::into).collect()),
        EditScope::Bsky { mark_sensitive, .. } => mark_sensitive.then(|| {
            attachments
                .iter()
                .map(|a| StoredAttachment {
                    is_sensitive: true,
                    ..a.clone()
                })
                .collect()
        }),
        EditScope::Seiran { .. } | EditScope::Own => None,
    };
    let attachments_changed = new_attachments.as_ref().is_some_and(|n| *n != attachments);
    let body_changed = edit.text.body != current.body;
    let html_changed = edit.text.content_html != current.content_html.as_deref();
    let (warning_changed, poll_changed, quote_changed) = match &edit.scope {
        EditScope::Fedi(fedi) => (
            fedi.content_warning != current.content_warning.as_deref(),
            poll_choices(fedi.poll) != poll_choices(current.poll.as_ref()),
            quote_differs(tx, &current, fedi).await?,
        ),
        EditScope::Bsky { .. } | EditScope::Seiran { .. } | EditScope::Own => (false, false, false),
    };
    if !(body_changed
        || html_changed
        || attachments_changed
        || warning_changed
        || poll_changed
        || quote_changed)
    {
        return Ok(PostEditOutcome::Unchanged);
    }

    match &edit.scope {
        EditScope::Seiran { history } if !history.is_empty() => {
            replace_versions(tx, post_id, &current, &attachments, edit, history).await?
        }
        _ => store_version(tx, post_id, &current, &attachments).await?,
    }

    sqlx::query("UPDATE posts SET edited_at = $2 WHERE id = $1")
        .bind(post_id)
        .bind(edit.edited_at)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE posts SET body = $2, content_html = $3, emoji_map = $4,
                mention_facets = COALESCE($5, mention_facets)
         WHERE id = $1",
    )
    .bind(post_id)
    .bind(edit.text.body)
    .bind(edit.text.content_html)
    .bind(edit.text.emoji_map)
    .bind(edit.text.mention_facets)
    .execute(&mut *tx)
    .await?;

    let mut extras = PostExtras::default();
    if body_changed {
        sqlx::query("DELETE FROM post_hashtags WHERE post_id = $1")
            .bind(post_id)
            .execute(&mut *tx)
            .await?;
        extras.hashtag_text = Some(edit.text.body.to_string());
    }
    match &edit.scope {
        EditScope::Fedi(fedi) => {
            sqlx::query("UPDATE posts SET content_warning = $2 WHERE id = $1")
                .bind(post_id)
                .bind(fedi.content_warning)
                .execute(&mut *tx)
                .await?;
            if poll_changed {
                replace_poll(tx, post_id, fedi.poll).await?;
            }
            if quote_changed {
                replace_quote(tx, post_id, current.quote_of_post_id, fedi).await?;
            }
            if attachments_changed {
                sqlx::query("DELETE FROM post_attachments WHERE post_id = $1")
                    .bind(post_id)
                    .execute(&mut *tx)
                    .await?;
                extras.attachments = fedi.attachments.to_vec();
            }
            if body_changed {
                sqlx::query("DELETE FROM post_link_cards WHERE post_id = $1")
                    .bind(post_id)
                    .execute(&mut *tx)
                    .await?;
                extras.link_cards = fedi.link_cards.to_vec();
            }
        }
        EditScope::Bsky { .. } => {
            if attachments_changed {
                sqlx::query("UPDATE post_attachments SET is_sensitive = TRUE WHERE post_id = $1")
                    .bind(post_id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
        EditScope::Seiran { .. } | EditScope::Own => {}
    }
    apply_post_extras(tx, post_id, &extras).await?;
    Ok(PostEditOutcome::Applied { body_changed })
}

async fn current_attachments(
    conn: &mut PgConnection,
    post_id: i64,
) -> Result<Vec<StoredAttachment>, sqlx::Error> {
    sqlx::query_as(
        "SELECT COALESCE(rtrim(sp.public_url, '/') || '/' || mf.storage_key, pa.remote_url, '') AS url,
                COALESCE(mf.mime_type, pa.remote_mime_type) AS mime_type,
                pa.remote_thumbnail_url AS thumbnail_url, pa.is_sensitive, pa.is_gif
         FROM post_attachments pa
         LEFT JOIN media_files mf ON mf.id = pa.media_file_id
         LEFT JOIN storage_providers sp ON sp.id = mf.storage_provider_id
         WHERE pa.post_id = $1
         ORDER BY pa.position",
    )
    .bind(post_id)
    .fetch_all(conn)
    .await
}

/// 引用元が変わったか。解決済みの引用元が今回だけ解決できなかった場合（引用元が削除された等）を
/// 「引用が変わった」と扱って参照を失わないよう、URI が同じ投稿を指すかで比べる。
async fn quote_differs(
    conn: &mut PgConnection,
    current: &CurrentPost,
    fedi: &FediEdit<'_>,
) -> Result<bool, sqlx::Error> {
    if fedi.quote_of_post_id.is_some() || current.quote_of_post_id.is_none() {
        return Ok(fedi.quote_of_post_id != current.quote_of_post_id
            || (fedi.quote_of_post_id.is_none()
                && fedi.quote_of_ap_uri != current.quote_of_ap_uri.as_deref()));
    }
    let Some(uri) = fedi.quote_uri else {
        return Ok(true);
    };
    let same: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM posts WHERE id = $1 AND (ap_object_id = $2 OR at_uri = $2))",
    )
    .bind(current.quote_of_post_id)
    .bind(uri)
    .fetch_one(conn)
    .await?;
    Ok(!same)
}

async fn store_version(
    conn: &mut PgConnection,
    post_id: i64,
    current: &CurrentPost,
    attachments: &[StoredAttachment],
) -> Result<(), sqlx::Error> {
    // 行ロック中なので、採番と INSERT の間に他の編集は割り込まない。
    let version: i32 = sqlx::query_scalar(
        "INSERT INTO post_versions
             (post_id, version, body, content_html, content_warning, emoji_map, mention_facets,
              poll, attachments, written_at, quote_of_post_id, quote_of_ap_uri,
              quote_of_ref_status)
         SELECT $1, COALESCE(MAX(version), 0) + 1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11,
                $12::post_reference_status
         FROM post_versions WHERE post_id = $1
         RETURNING version",
    )
    .bind(post_id)
    .bind(&current.body)
    .bind(&current.content_html)
    .bind(&current.content_warning)
    .bind(&current.emoji_map)
    .bind(&current.mention_facets)
    .bind(&current.poll)
    .bind(sqlx::types::Json(attachments))
    .bind(current.edited_at.unwrap_or(current.created_at))
    .bind(current.quote_of_post_id)
    .bind(&current.quote_of_ap_uri)
    .bind(&current.quote_of_ref_status)
    .fetch_one(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM post_versions WHERE post_id = $1 AND version > 1 AND version <= $2")
        .bind(post_id)
        .bind(version - MAX_STORED_VERSIONS + 1)
        .execute(&mut *conn)
        .await
        .map(|_| ())
}

/// 過去の版を、元サーバーが示した履歴で置き換える。本文以外は編集で変わらないので現在の値を使う。
async fn replace_versions(
    conn: &mut PgConnection,
    post_id: i64,
    current: &CurrentPost,
    attachments: &[StoredAttachment],
    edit: &PostEdit<'_>,
    history: &[SeiranPostVersion],
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM post_versions WHERE post_id = $1")
        .bind(post_id)
        .execute(&mut *conn)
        .await?;
    for (version, past) in (1..=MAX_STORED_VERSIONS).zip(history) {
        // 最初の版は投稿日時と一致させる（一致しない版は「編集された版」として表示される）。
        let written_at = if version == 1 {
            current.created_at
        } else {
            past.written_at
        };
        sqlx::query(
            "INSERT INTO post_versions
                 (post_id, version, body, content_warning, emoji_map, mention_facets, poll,
                  attachments, written_at, quote_of_post_id, quote_of_ap_uri, quote_of_ref_status)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12::post_reference_status)",
        )
        .bind(post_id)
        .bind(version)
        .bind(&past.body)
        .bind(&current.content_warning)
        .bind(edit.text.emoji_map)
        .bind(&current.mention_facets)
        .bind(&current.poll)
        .bind(sqlx::types::Json(attachments))
        .bind(written_at)
        .bind(current.quote_of_post_id)
        .bind(&current.quote_of_ap_uri)
        .bind(&current.quote_of_ref_status)
        .execute(&mut *conn)
        .await?;
    }
    Ok(())
}

/// アンケートを差し替える。選択肢が変わると票の対応が失われるので、このサーバーで記録した票も消す。
async fn replace_poll(
    conn: &mut PgConnection,
    post_id: i64,
    poll: Option<&serde_json::Value>,
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM poll_votes WHERE post_id = $1")
        .bind(post_id)
        .execute(&mut *conn)
        .await?;
    sqlx::query("UPDATE posts SET poll = $2, poll_fetched_at = now() WHERE id = $1")
        .bind(post_id)
        .bind(poll)
        .execute(&mut *conn)
        .await
        .map(|_| ())
}

/// 引用元を差し替える。`quote_count` のトリガーは INSERT と論理削除でしか動かないので、ここで合わせる。
async fn replace_quote(
    conn: &mut PgConnection,
    post_id: i64,
    old_quote: Option<i64>,
    fedi: &FediEdit<'_>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE posts SET quote_of_post_id = $2, quote_of_ap_uri = $3,
                quote_of_ref_status = $4::post_reference_status
         WHERE id = $1",
    )
    .bind(post_id)
    .bind(fedi.quote_of_post_id)
    .bind(fedi.quote_of_ap_uri)
    .bind(fedi.quote_of_ref_status)
    .execute(&mut *conn)
    .await?;
    if old_quote == fedi.quote_of_post_id {
        return Ok(());
    }
    sqlx::query(
        "UPDATE posts SET quote_count = GREATEST(
             quote_count + CASE WHEN id = $2 THEN 1 ELSE -1 END, 0)
         WHERE id = $1 OR id = $2",
    )
    .bind(old_quote)
    .bind(fedi.quote_of_post_id)
    .execute(&mut *conn)
    .await
    .map(|_| ())
}

/// 過去の版1つ。
#[derive(Debug, sqlx::FromRow)]
pub struct PostVersionRow {
    pub body: String,
    pub content_html: Option<String>,
    pub content_warning: Option<String>,
    pub emoji_map: Option<serde_json::Value>,
    pub mention_facets: Option<serde_json::Value>,
    pub poll: Option<serde_json::Value>,
    pub attachments: sqlx::types::Json<Vec<StoredAttachment>>,
    pub written_at: DateTime<Utc>,
    pub quote_of_post_id: Option<i64>,
    pub quote_of_ref_status: Option<String>,
}

/// 過去の版を新しい順に返す（現在の内容は含まない）。版を残した時点で未取り込みだった引用元は、
/// その後に取り込まれていればそれを返す。
pub async fn past_versions(
    pool: &PgPool,
    post_id: i64,
) -> Result<Vec<PostVersionRow>, sqlx::Error> {
    sqlx::query_as(
        "SELECT v.body, v.content_html, v.content_warning, v.emoji_map, v.mention_facets, v.poll,
                v.attachments, v.written_at,
                COALESCE(v.quote_of_post_id,
                    (SELECT q.id FROM posts q
                     WHERE q.ap_object_id = v.quote_of_ap_uri OR q.at_uri = v.quote_of_ap_uri
                     LIMIT 1)) AS quote_of_post_id,
                v.quote_of_ref_status::text AS quote_of_ref_status
         FROM post_versions v WHERE v.post_id = $1 ORDER BY v.version DESC",
    )
    .bind(post_id)
    .fetch_all(pool)
    .await
}
