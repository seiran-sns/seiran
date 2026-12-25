//! 自分の投稿の編集。
//!
//! Bluesky の AppView が受け付ける編集（投稿から5分以内・1回だけ・本文だけ、リンク等は変えられない）
//! に合わせた条件を、Fedi だけに流す投稿も含めてすべての投稿に課す。

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use seiran_common::atp::service::AtpCommitError;
use seiran_common::atp::{apply_bsky_facets, ParsedFacet};
use seiran_common::post_edit_text;
use seiran_common::repository::post_edit::{
    self, EditScope, EditedText, OwnPostForEdit, PostEdit, PostEditOutcome,
};

use super::creation::resolve_local_emoji_map;
use super::validation::validate_text_length;
use super::*;

const EDIT_WINDOW_MINUTES: i64 = 5;

#[derive(Deserialize)]
pub struct EditNoteRequest {
    pub text: String,
}

/// `GET /api/notes/:id/edit` の応答。
#[derive(Serialize)]
pub struct EditSourceResponse {
    pub text: String,
}

/// `GET /api/notes/:id/edit` — 編集の元にする本文。表示用の本文はメンションを解決して書き換えて
/// いることがあり、それを編集して送るとメンションが変わったことになってしまう。編集できない投稿では
/// `PATCH` と同じエラーを返す。
pub async fn edit_source(
    Path(note_id): Path<String>,
    me: AuthedUser,
    State(state): State<AppState>,
) -> Result<Json<EditSourceResponse>, ApiError> {
    me.require_not_did_moved_out()?;
    let post = editable_post(&state, me.actor_id, parse_note_id(&note_id)?, Utc::now()).await?;
    Ok(Json(EditSourceResponse { text: post.body }))
}

fn parse_note_id(id: &str) -> Result<i64, ApiError> {
    id.parse()
        .map_err(|_| ApiError::BadRequest("INVALID_NOTE_ID".to_owned()))
}

/// `PATCH /api/notes/:id` — 自分の投稿の本文を編集する。
pub async fn edit_note(
    Path(note_id): Path<String>,
    me: AuthedUser,
    State(state): State<AppState>,
    Json(req): Json<EditNoteRequest>,
) -> Result<Json<NoteResponse>, ApiError> {
    me.require_not_did_moved_out()?;
    let post_id = parse_note_id(&note_id)?;
    let now = Utc::now();
    let post = editable_post(&state, me.actor_id, post_id, now).await?;
    if req.text.trim().is_empty() {
        return Err(ApiError::BadRequest("text は空にできません".to_owned()));
    }
    if req.text == post.body {
        return Err(ApiError::BadRequest("EDIT_NOT_CHANGED".to_owned()));
    }
    if !post_edit_text::has_same_elements(&post.body, &req.text) {
        return Err(ApiError::BadRequest("EDIT_ELEMENTS_CHANGED".to_owned()));
    }
    let record = match current_record(&state, &post).await? {
        Some(record) if post.content_warning.is_some() => {
            Some(post_edit_text::edited_cw_record(&record))
        }
        Some(record) => Some(
            post_edit_text::edited_record(&record, &post.body, &req.text)
                .ok_or(ApiError::Conflict("EDIT_NOT_SUPPORTED_FOR_POST"))?,
        ),
        None => None,
    };
    // Bluesky に流す本文は表記の変換で伸びるので、変換後の長さで確かめる。CW 付きは警告文だけが
    // 流れるので、本文は Fedi の上限だけを見る。
    let bsky_text = record
        .as_ref()
        .filter(|_| post.content_warning.is_none())
        .and_then(|r| r["text"].as_str());
    validate_text_length(&req.text, bsky_text)?;

    save_edit(&state, post_id, &post, &req.text, record.as_ref(), now).await?;

    let edited = state
        .posts
        .find_by_id_for_viewer(post_id, Some(me.actor_id))
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .ok_or(ApiError::NotFound("NOTE_NOT_FOUND"))?;
    build_note_responses(&state, vec![edited], Some(me.actor_id))
        .await
        .pop()
        .map(Json)
        .ok_or(ApiError::NotFound("NOTE_NOT_FOUND"))
}

/// 外部の ATP クライアントが書き換えたレコード（`putRecord`）を、投稿の編集として反映する。
/// 新しいレコードの CID を返す。
pub async fn edit_post_from_record(
    state: &AppState,
    actor_id: i64,
    post_id: i64,
    edited: &JsonValue,
) -> Result<String, ApiError> {
    let now = Utc::now();
    let post = editable_post(state, actor_id, post_id, now).await?;
    let record = current_record(state, &post)
        .await?
        .ok_or(ApiError::Conflict("EDIT_NOT_SUPPORTED_FOR_POST"))?;
    // CW 付きの投稿のレコードの本文は警告文で、投稿の本文ではない。
    if post.content_warning.is_some() || !differs_only_in_text(&record, edited) {
        return Err(ApiError::BadRequest("EDIT_TEXT_ONLY".to_owned()));
    }
    let body = post_edit_text::body_from_edited_record(&record, &post.body, edited)
        .ok_or_else(|| ApiError::BadRequest("EDIT_ELEMENTS_CHANGED".to_owned()))?;
    if body == post.body {
        return Err(ApiError::BadRequest("EDIT_NOT_CHANGED".to_owned()));
    }
    if body.trim().is_empty() {
        return Err(ApiError::BadRequest("text は空にできません".to_owned()));
    }
    // 送られてきたレコードではなく、手元のレコードの本文だけを差し替えたものをコミットする
    // （クライアントが知らない拡張フィールドを落としていると、編集ごと却下されるため）。
    let record = post_edit_text::edited_record(&record, &post.body, &body)
        .ok_or(ApiError::Conflict("EDIT_NOT_SUPPORTED_FOR_POST"))?;
    validate_text_length(&body, record["text"].as_str())?;
    save_edit(state, post_id, &post, &body, Some(&record), now)
        .await?
        .ok_or_else(|| ApiError::Internal("編集後のレコードの CID がありません".to_owned()))
}

/// 本文・facet 以外が同じか。言語と`seiranPost`は、クライアントが付け直したり落としたりしうるが、
/// 手元の値を使い続けるので比べない。
fn differs_only_in_text(current: &JsonValue, edited: &JsonValue) -> bool {
    let rest = |record: &JsonValue| {
        let mut rest = record.clone();
        if let Some(fields) = rest.as_object_mut() {
            for key in ["text", "facets", "langs", "seiranPost"] {
                fields.remove(key);
            }
        }
        rest
    };
    rest(current) == rest(edited)
}

/// 編集できる自分の投稿を返す。
async fn editable_post(
    state: &AppState,
    actor_id: i64,
    post_id: i64,
    now: DateTime<Utc>,
) -> Result<OwnPostForEdit, ApiError> {
    let post = post_edit::own_post_for_edit(&state.db, post_id)
        .await
        .map_err(|e| ApiError::Internal(format!("投稿取得失敗: {e}")))?
        .ok_or(ApiError::NotFound("NOTE_NOT_FOUND"))?;
    if post.actor_id != actor_id {
        return Err(ApiError::Forbidden("NOT_YOUR_POST"));
    }
    // Bluesky の DM には編集が無い。リポストには本文が無い。
    if post.visibility == "direct" || post.is_repost {
        return Err(ApiError::BadRequest(
            "EDIT_NOT_SUPPORTED_FOR_POST".to_owned(),
        ));
    }
    if post.edited_at.is_some() {
        return Err(ApiError::Conflict("ALREADY_EDITED"));
    }
    if now - post.created_at > Duration::minutes(EDIT_WINDOW_MINUTES) {
        return Err(ApiError::Conflict("EDIT_WINDOW_CLOSED"));
    }
    if post.bsky_commit_pending {
        return Err(ApiError::Conflict("EDIT_BSKY_COMMIT_PENDING"));
    }
    Ok(post)
}

/// 投稿の現在の Bluesky のレコード。Bluesky に流していない投稿は`None`。
async fn current_record(
    state: &AppState,
    post: &OwnPostForEdit,
) -> Result<Option<JsonValue>, ApiError> {
    let (Some(_), Some(cid)) = (&post.at_rkey, &post.at_cid) else {
        return Ok(None);
    };
    let bytes = seiran_common::repository::atp::block_bytes(&state.db, post.actor_id, cid)
        .await
        .map_err(|e| ApiError::Internal(format!("レコード取得失敗: {e}")))?
        .ok_or_else(|| ApiError::Internal(format!("レコードがありません: {cid}")))?;
    seiran_common::atp::decode_dagcbor_to_json(&bytes)
        .map(Some)
        .map_err(|e| ApiError::Internal(format!("レコードのデコード失敗: {e}")))
}

/// 外部の ATP クライアントで作った投稿は、本文中のメンションの位置を持つ。編集後の位置に直す。
fn moved_mention_facets(
    post: &OwnPostForEdit,
    body: &str,
    record: Option<&JsonValue>,
) -> Result<Option<JsonValue>, ApiError> {
    let has_facets = post
        .mention_facets
        .as_ref()
        .and_then(JsonValue::as_array)
        .is_some_and(|facets| !facets.is_empty());
    if !has_facets {
        return Ok(None);
    }
    record
        .and_then(|record| {
            let facets: Vec<ParsedFacet> = serde_json::from_value(record["facets"].clone()).ok()?;
            let (rebuilt, moved) = apply_bsky_facets(record["text"].as_str()?, facets);
            (rebuilt == body).then_some(moved)
        })
        .map(Some)
        .ok_or(ApiError::Conflict("EDIT_NOT_SUPPORTED_FOR_POST"))
}

/// 編集を保存して両プロトコルへ流す。`record`があれば、その新しい CID を返す。
async fn save_edit(
    state: &AppState,
    post_id: i64,
    post: &OwnPostForEdit,
    body: &str,
    record: Option<&JsonValue>,
    now: DateTime<Utc>,
) -> Result<Option<String>, ApiError> {
    let (emoji_map, _) =
        resolve_local_emoji_map(state, &with_poll_option_names(body, post.poll.as_ref())).await;
    let mention_facets = moved_mention_facets(post, body, record)?;
    let edit = PostEdit {
        edited_at: now,
        text: EditedText {
            body,
            content_html: None,
            emoji_map: &emoji_map,
            mention_facets: mention_facets.as_ref(),
        },
        scope: EditScope::Own,
    };
    let cid = match (record, &post.at_rkey) {
        (Some(record), Some(rkey)) => {
            let cid = state
                .atp_service
                .commit_post_edit(post.actor_id, post_id, rkey, record, &edit)
                .await
                .map_err(|e| match e {
                    AtpCommitError::PostEditRejected => ApiError::Conflict("ALREADY_EDITED"),
                    e => ApiError::Internal(format!("編集の ATP コミット失敗: {e}")),
                })?;
            Some(seiran_common::atp::cid_to_string(&cid))
        }
        _ => {
            let outcome = post_edit::apply_post_edit(&state.db, post_id, &edit)
                .await
                .map_err(|e| ApiError::Internal(format!("編集の保存失敗: {e}")))?;
            if !matches!(outcome, PostEditOutcome::Applied { .. }) {
                return Err(ApiError::Conflict("ALREADY_EDITED"));
            }
            None
        }
    };
    tracing::info!("[edit_note] 編集を反映: post_id={post_id}");

    if post.deliver_fedi {
        state
            .enqueue_ap_delivery(post.actor_id, ApDeliveryKind::NoteEdit { post_id })
            .await;
    }
    seiran_common::streaming::broadcast_note_edited(
        &state.stream_hub,
        state.follows.as_ref(),
        &state.db,
        post_id,
    )
    .await;
    Ok(cid)
}
