//! Misskey 実物のパス・POSTオンリー規約に合わせた**追加**エンドポイント。
//!
//! 書き込み系（リアクション作成/削除・リノート取消・フォロー作成/削除）は既存の
//! `handlers::notes`/`handlers::follows` の関数を直接呼び出して副作用（AP/ATP配送・
//! ストリーミング配信）ロジックを再利用し、成功時のレスポンスだけ Misskey 流
//! （`204 No Content`）に整形する。エラー時は既存の `ApiError` 形状をそのまま返す
//! （Misskey 本家のエラーID/種別は再現していない。将来の課題）。

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Json,
};

/// POST /api/endpoints
///
/// Misskeyクライアントが利用可能なAPIを機能検出するための一覧。
/// Ariaはここに`emojis`がある場合だけ`POST /api/emojis`を呼ぶ。
pub async fn endpoints() -> Json<Vec<&'static str>> {
    Json(vec![
        "admin/emoji/add",
        "admin/emoji/list",
        "admin/emoji/list-remote",
        "admin/show-users",
        "announcements",
        "ap/show",
        "drive/files",
        "drive/files/attached-notes",
        "drive/files/create",
        "drive/files/show",
        "drive/files/update",
        "drive/folders",
        "drive/folders/create",
        "drive/folders/show",
        "emojis",
        "following/create",
        "following/delete",
        "i",
        "i/notifications",
        "meta",
        "notes/children",
        "notes/create",
        "notes/delete",
        "notes/drafts/count",
        "notes/drafts/create",
        "notes/drafts/delete",
        "notes/drafts/list",
        "notes/drafts/update",
        "notes/global-timeline",
        "notes/hybrid-timeline",
        "notes/local-timeline",
        "notes/mentions",
        "notes/polls/vote",
        "notes/reactions",
        "notes/reactions/create",
        "notes/reactions/delete",
        "notes/renotes",
        "notes/replies",
        "notes/search",
        "notes/search-by-tag",
        "notes/show",
        "notes/timeline",
        "notes/unrenote",
        "notes/user-list-timeline",
        "notifications/create",
        "stats",
        "users/clips",
        "users/featured-notes",
        "users/flashs",
        "users/followers",
        "users/following",
        "users/gallery/posts",
        "users/lists/list",
        "users/lists/pull",
        "users/lists/push",
        "users/lists/show",
        "users/notes",
        "users/pages",
        "users/reactions",
        "users/show",
    ])
}
use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use seiran_common::repository::actor_search::ActorOrigin;
use seiran_common::repository::{
    Actor, FollowListRow, NewAppNotification, NotificationFilter, Page, ReferencingKinds,
};

use crate::error::ApiError;
use crate::handlers::actor_search::{
    search_user_ids, search_user_ids_by_username_and_host, UserSearch,
};
use crate::handlers::follows::FollowTargetRequest;
use crate::handlers::notes::dto::CreateNoteRequest;
use crate::handlers::notes::ReactRequest;
use crate::middleware::{AuthedUser, MaybeAuthedUser};
use crate::AppState;

use super::convert::{
    build_me_detailed, build_note, build_notes, build_notifications, build_user_detailed,
    build_users_detailed, user_lite, ActorSummary,
};
use super::types::{
    MisskeyFollowRelation, MisskeyMeDetailed, MisskeyNote, MisskeyNoteReaction,
    MisskeyNotification, MisskeyStats, MisskeyUserDetailed, MisskeyUserList, MisskeyUserLite,
    MisskeyUserReaction,
};

// ─── リクエストDTO（Misskey 本家の camelCase フィールド名に合わせる） ──────────

/// Misskey 共通のカーソル指定（`limit`/`sinceId`/`untilId`）。各リクエストボディに
/// `#[serde(flatten)]`で埋め込み、`page`で`Page`へ正規化する。
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct CursorParams {
    pub limit: Option<i64>,
    pub since_id: Option<String>,
    pub until_id: Option<String>,
}

impl CursorParams {
    /// `limit`は1〜100に丸め、未指定なら`default_limit`。数値として解釈できないIDは無視する。
    pub(super) fn page(&self, default_limit: i64) -> Page {
        let parse = |id: &Option<String>| id.as_deref().and_then(|s| s.parse::<i64>().ok());
        Page {
            limit: self.limit.unwrap_or(default_limit).clamp(1, 100),
            until_id: parse(&self.until_id),
            since_id: parse(&self.since_id),
        }
    }
}

#[derive(Deserialize, Default)]
pub struct TimelineBody {
    #[serde(flatten)]
    pub cursor: CursorParams,
}

#[derive(Deserialize)]
pub struct NotesMentionsBody {
    pub visibility: Option<String>,
    #[serde(flatten)]
    pub cursor: CursorParams,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotesSearchBody {
    pub query: String,
    /// この投稿者の投稿だけ。
    pub user_id: Option<String>,
    /// 投稿者のサーバー（`.` はこのサーバー）。
    pub host: Option<String>,
    /// この時刻（エポックミリ秒）以降の投稿だけ（その時刻を含む）。
    pub range_start_at: Option<i64>,
    /// この時刻（エポックミリ秒）以前の投稿だけ（その時刻を含む）。
    pub range_end_at: Option<i64>,
    /// `sinceId` の代わりに時刻（エポックミリ秒）で指定するカーソル。`sinceId` があればそちら。
    pub since_date: Option<i64>,
    /// `untilId` の代わりに時刻（エポックミリ秒）で指定するカーソル。`untilId` があればそちら。
    pub until_date: Option<i64>,
    #[serde(flatten)]
    pub cursor: CursorParams,
}

#[derive(Deserialize)]
pub struct NotesSearchByTagBody {
    pub tag: String,
    #[serde(flatten)]
    pub cursor: CursorParams,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteIdBody {
    pub note_id: String,
}

/// `notes/replies`・`notes/children`・`notes/renotes` 共通のリクエストボディ。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteCursorBody {
    pub note_id: String,
    #[serde(flatten)]
    pub cursor: CursorParams,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReactionCreateBody {
    pub note_id: String,
    pub reaction: String,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UserShowBody {
    pub user_id: Option<String>,
    /// 複数ID一括取得（`MisskeyUsers.showByIds`、リストメンバー一覧画面等）。指定時は
    /// `user_id`/`username`より優先し、レスポンスも単一オブジェクトではなく配列になる
    /// （本家Misskey準拠）。
    pub user_ids: Option<Vec<String>>,
    pub username: Option<String>,
    pub host: Option<String>,
}

/// `POST /api/users/show`のレスポンス。`userIds`未指定時は単一オブジェクト、指定時は
/// 配列（本家Misskey準拠）。`misskey_dart`側の`MisskeyUsers.show`/`showByIds`はそれぞれ
/// 対応する形しかデコードしないため、`#[serde(untagged)]`で呼び出し方に応じた形を返す。
#[derive(Serialize)]
#[serde(untagged)]
pub enum UsersShowResponse {
    Single(Box<MisskeyUserDetailed>),
    Many(Vec<MisskeyUserDetailed>),
}

/// `POST /api/users/notes`・`users/reactions`・`users/following`・`users/followers` 共通の
/// リクエストボディ（#81）。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserCursorBody {
    pub user_id: String,
    #[serde(flatten)]
    pub cursor: CursorParams,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowingBody {
    pub user_id: String,
}

/// `POST /api/notes/reactions` のリクエストボディ（#81）。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotesReactionsBody {
    pub note_id: String,
    /// 省略すると全種別のリアクションを返す（本家 Misskey と同じ）。
    #[serde(rename = "type")]
    pub reaction_type: Option<String>,
    pub limit: Option<i64>,
}

fn default_true() -> bool {
    true
}

/// `POST /api/i/notifications` のリクエストボディ。Misskey 本家の paramDef に合わせる
/// （`sinceDate`/`untilDate` は seiran では未対応、`sinceId`/`untilId` のみ）。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationsBody {
    #[serde(flatten)]
    pub cursor: CursorParams,
    #[serde(default = "default_true")]
    pub mark_as_read: bool,
    pub include_types: Option<Vec<String>>,
    pub exclude_types: Option<Vec<String>>,
    /// seiran 独自拡張: 通知の発生元ユーザー（`userId`）で絞り込む。`includeTypes` と AND。
    pub user_ids: Option<Vec<String>>,
    /// seiran 独自拡張: 対象ポストが削除済み等で `note` を付けられない通知も返す（seiran UI 用）。
    /// 既定では返さない。Misskey のクライアントはリアクション等の通知に必ず `note` がある
    /// 前提で読むので、無いとそこで止まる。
    #[serde(default)]
    pub include_noteless: bool,
}

// ─── 共通ヘルパー ───────────────────────────────────────────────────────

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError::Internal(e.to_string())
}

/// Misskey の `userId`/`noteId`/`listId`（文字列）を数値IDへ変換する。解釈できなければ
/// `not_found`（本家Misskeyは存在しないIDと同じエラーを返す）。
fn parse_id(id: &str, not_found: &'static str) -> Result<i64, ApiError> {
    id.parse().map_err(|_| ApiError::NotFound(not_found))
}

/// 既存ハンドラの成功レスポンスを Misskey 流の `204 No Content` に整形する。
/// エラー時（2xx以外）は既存の ApiError レスポンスをそのまま透過する。
fn as_no_content(resp: Response) -> Response {
    if resp.status().is_success() {
        StatusCode::NO_CONTENT.into_response()
    } else {
        resp
    }
}

/// リモートアクターのプロフィール（avatar_url/banner_url等）再取得。カスタムAPI
/// （handlers::users::user_profile）と同じ「表示時再検証」パターン。
async fn refresh_if_remote(state: &AppState, actor: &Actor) {
    if actor.actor_type != "local" {
        state.enqueue_remote_profile_refresh(actor.id).await;
    }
}

// ─── 自分自身・ユーザー ─────────────────────────────────────────────────

/// POST /api/i
pub async fn api_i(
    user: AuthedUser,
    State(state): State<AppState>,
) -> Result<Json<MisskeyMeDetailed>, ApiError> {
    let actor = state
        .actors
        .find_by_id(user.actor_id)
        .await
        .map_err(internal)?
        .ok_or(ApiError::NotFound("NOT_FOUND"))?;
    Ok(Json(build_me_detailed(&state, &actor).await))
}

/// POST /api/users/show
pub async fn users_show(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<UserShowBody>,
) -> Result<Json<UsersShowResponse>, ApiError> {
    let my_actor_id = me.map(|u| u.actor_id);

    if let Some(uids) = body.user_ids {
        let ids: Vec<i64> = uids.iter().filter_map(|s| s.parse::<i64>().ok()).collect();
        let actors = state.actors.find_by_ids(&ids).await.map_err(internal)?;
        for actor in &actors {
            refresh_if_remote(&state, actor).await;
        }
        let mut detailed_by_id = build_users_detailed(&state, &actors, my_actor_id).await;
        // 呼び出し側が渡した順序を保つ（見つからなかったIDは結果から除外、本家Misskey準拠）。
        let ordered: Vec<MisskeyUserDetailed> = ids
            .into_iter()
            .filter_map(|id| detailed_by_id.remove(&id))
            .collect();
        return Ok(Json(UsersShowResponse::Many(ordered)));
    }

    let actor = if let Some(uid) = body.user_id {
        let id = parse_id(&uid, "USER_NOT_FOUND")?;
        state.actors.find_by_id(id).await
    } else if let Some(username) = body.username {
        let domain = body.host.unwrap_or_else(|| state.local_domain.to_string());
        state
            .actors
            .find_by_username_domain(&username, &domain)
            .await
    } else {
        return Err(ApiError::BadRequest(
            "USER_ID_OR_USERNAME_REQUIRED".to_owned(),
        ));
    }
    .map_err(internal)?
    .ok_or(ApiError::NotFound("USER_NOT_FOUND"))?;

    refresh_if_remote(&state, &actor).await;
    Ok(Json(UsersShowResponse::Single(Box::new(
        build_user_detailed(&state, &actor, my_actor_id).await,
    ))))
}

/// POST /api/users/notes — プロフィール画面のノートタブ（Aria等）。
/// カスタムAPI `GET /api/users/posts`（`handlers::users::user_posts`）と同じ
/// `timeline_by_actor` を使うが、`exclude_direct=true` はカスタムAPI側の
/// `build_profile_response` 初回取得と同じ扱い（DMをプロフィール投稿一覧に含めない）。
pub async fn users_notes(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<UserCursorBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let my_actor_id = me.map(|u| u.actor_id);
    let actor_id = parse_id(&body.user_id, "USER_NOT_FOUND")?;
    let page = body.cursor.page(10);
    let rows = state
        .posts
        .timeline_by_actor(
            actor_id,
            my_actor_id,
            page.limit,
            page.until_id,
            page.since_id,
            true,
        )
        .await
        .map_err(internal)?;
    Ok(Json(build_notes(&state, rows, my_actor_id).await))
}

/// `POST /api/users/search` のリクエストボディ（Misskey 準拠）。
#[derive(Deserialize)]
pub struct UsersSearchBody {
    pub query: String,
    #[serde(default)]
    pub offset: i64,
    pub limit: Option<i64>,
    #[serde(default)]
    pub origin: UsersSearchOrigin,
    #[serde(default = "default_true")]
    pub detail: bool,
}

#[derive(Deserialize, Default, Clone, Copy)]
#[serde(rename_all = "lowercase")]
pub enum UsersSearchOrigin {
    Local,
    Remote,
    #[default]
    Combined,
}

impl From<UsersSearchOrigin> for ActorOrigin {
    fn from(o: UsersSearchOrigin) -> Self {
        match o {
            UsersSearchOrigin::Local => Self::Local,
            UsersSearchOrigin::Remote => Self::Remote,
            UsersSearchOrigin::Combined => Self::Any,
        }
    }
}

/// `POST /api/users/search-by-username-and-host` のリクエストボディ（Misskey 準拠）。
#[derive(Deserialize)]
pub struct UsersSearchByUsernameAndHostBody {
    pub username: Option<String>,
    pub host: Option<String>,
    pub limit: Option<i64>,
    #[serde(default = "default_true")]
    pub detail: bool,
}

/// ユーザー一覧の応答。`detail: false` なら `UserLite`（Misskey 準拠）。
#[derive(Serialize)]
#[serde(untagged)]
pub enum UsersListResponse {
    Detailed(Vec<MisskeyUserDetailed>),
    Lite(Vec<MisskeyUserLite>),
}

/// 検索結果の ID 列を、その順のまま `UserDetailed`（`detail: false` なら `UserLite`）にする。
async fn build_users_in_order(
    state: &AppState,
    ids: &[i64],
    viewer: Option<i64>,
    detail: bool,
) -> Result<UsersListResponse, ApiError> {
    let actors = state.actors.find_by_ids(ids).await.map_err(internal)?;
    let mut by_id = build_users_detailed(state, &actors, viewer).await;
    let ordered = ids.iter().filter_map(|id| by_id.remove(id));
    Ok(if detail {
        UsersListResponse::Detailed(ordered.collect())
    } else {
        UsersListResponse::Lite(ordered.map(|u| u.lite).collect())
    })
}

/// POST /api/users/search — 表示名・ハンドルでユーザーを探す。検索は Mastodon 互換の
/// `accounts/search` と同じ `actor_search::search_user_ids`。検索画面からの検索なので、
/// ポストの検索（`notes/search`）と同じくログイン必須で、同じ回数制限の枠で数える（続きの
/// 読み込みは数えない）。メンションの補完（`search-by-username-and-host`）は数えない。
pub async fn users_search(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<UsersSearchBody>,
) -> Result<Json<UsersListResponse>, ApiError> {
    if body.query.trim().is_empty() {
        return Ok(Json(UsersListResponse::Detailed(Vec::new())));
    }
    crate::rate_limit::check_search_rate_limit(&state, user.actor_id, body.offset == 0).await?;
    let viewer = Some(user.actor_id);
    let search = UserSearch {
        query: &body.query,
        origin: body.origin.into(),
        viewer,
        following_only: false,
        resolve: false,
        limit: body.limit.unwrap_or(10).clamp(1, 100),
        offset: body.offset,
    };
    let ids = search_user_ids(&state, &search).await?;
    Ok(Json(
        build_users_in_order(&state, &ids, viewer, body.detail).await?,
    ))
}

/// POST /api/users/search-by-username-and-host — メンションの補完。ユーザー名の前方一致と
/// サーバーで絞り、フォロー中の相手を先に並べる。
pub async fn users_search_by_username_and_host(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<UsersSearchByUsernameAndHostBody>,
) -> Result<Json<UsersListResponse>, ApiError> {
    let viewer = me.map(|u| u.actor_id);
    let ids = search_user_ids_by_username_and_host(
        &state,
        viewer,
        body.username.as_deref(),
        body.host.as_deref(),
        body.limit.unwrap_or(10).clamp(1, 100),
    )
    .await?;
    Ok(Json(
        build_users_in_order(&state, &ids, viewer, body.detail).await?,
    ))
}

// ─── ノート ──────────────────────────────────────────────────────────

/// POST /api/notes/show
pub async fn notes_show(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NoteIdBody>,
) -> Result<Json<MisskeyNote>, ApiError> {
    let my_actor_id = me.map(|u| u.actor_id);
    let post_id = parse_id(&body.note_id, "NOTE_NOT_FOUND")?;
    let post = state
        .posts
        .find_by_id_for_viewer(post_id, my_actor_id)
        .await
        .map_err(internal)?
        .ok_or(ApiError::NotFound("NOTE_NOT_FOUND"))?;
    Ok(Json(build_note(&state, post, my_actor_id).await))
}

/// `notes/replies`・`notes/children`・`notes/renotes` の共通処理。対象ノートが無い・見えない
/// 場合もエラーにせず、閲覧者に見える参照元だけを返す（本家 Misskey と同じ）。
async fn referencing_notes(
    state: &AppState,
    me: Option<AuthedUser>,
    body: NoteCursorBody,
    kinds: ReferencingKinds,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let my_actor_id = me.map(|u| u.actor_id);
    let note_id = parse_id(&body.note_id, "NOTE_NOT_FOUND")?;
    let rows = state
        .posts
        .referencing_posts(note_id, kinds, body.cursor.page(10), my_actor_id)
        .await
        .map_err(internal)?;
    Ok(Json(build_notes(state, rows, my_actor_id).await))
}

/// POST /api/notes/replies — 直接の返信。
pub async fn notes_replies(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NoteCursorBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let kinds = ReferencingKinds {
        replies: true,
        ..Default::default()
    };
    referencing_notes(&state, me, body, kinds).await
}

/// POST /api/notes/children — 直接の返信と引用。
pub async fn notes_children(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NoteCursorBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let kinds = ReferencingKinds {
        replies: true,
        quotes: true,
        ..Default::default()
    };
    referencing_notes(&state, me, body, kinds).await
}

/// POST /api/notes/renotes — リノートと引用（Misskey は引用もリノートとして扱う）。
pub async fn notes_renotes(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NoteCursorBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let kinds = ReferencingKinds {
        quotes: true,
        reposts: true,
        ..Default::default()
    };
    referencing_notes(&state, me, body, kinds).await
}

/// POST /api/notes/create — seiran UI と Misskey 互換クライアントが共有する投稿。
/// 処理は `notes::create_note` そのもので、応答に Misskey の形 `createdNote` を足すだけ。
/// Misskey クライアントは `createdNote` が無いと、投稿できていても失敗として扱う。seiran UI は
/// 従来どおりトップレベルの `NoteResponse` を読み、足した項目は無視する（古い版の UI も同じ）。
pub async fn notes_create(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(req): Json<CreateNoteRequest>,
) -> Response {
    let actor_id = user.actor_id;
    let resp = crate::handlers::notes::create_note(user, State(state.clone()), Json(req))
        .await
        .into_response();
    if !resp.status().is_success() {
        return resp;
    }
    let bytes = match axum::body::to_bytes(resp.into_body(), usize::MAX).await {
        Ok(bytes) => bytes,
        Err(e) => return internal(e).into_response(),
    };
    let mut body: serde_json::Value = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return internal(e).into_response(),
    };
    let created = match body["id"].as_str().and_then(|s| s.parse::<i64>().ok()) {
        Some(id) => state
            .posts
            .find_by_id_for_viewer(id, Some(actor_id))
            .await
            .ok()
            .flatten(),
        None => None,
    };
    // 投稿自体はできているので、Misskey の形を組めなくても失敗にはしない
    // （seiran UI はトップレベルだけを読む）。
    if let Some(post) = created {
        let note = build_note(&state, post, Some(actor_id)).await;
        if let (Some(obj), Ok(note)) = (body.as_object_mut(), serde_json::to_value(note)) {
            obj.insert("createdNote".to_owned(), note);
        }
    }
    Json(body).into_response()
}

#[derive(Deserialize)]
pub struct ApShowBody {
    pub uri: String,
}

/// `type`（`"Note"`/`"User"`）＋`object`（フルオブジェクト）を本家Misskey準拠の
/// `{"type": "...", "object": {...}}`形へ組み立てる。
#[derive(Serialize)]
#[serde(tag = "type", content = "object")]
pub enum ApShowResponse {
    Note(Box<MisskeyNote>),
    User(Box<MisskeyUserDetailed>),
}

/// POST /api/ap/show（`MisskeyAp.show`）— Ariaの「ほかのアカウントで開く」機能で、
/// 他のMisskeyサーバー等で見ているノート/ユーザーを自分（seiran）のアカウントで開き直す
/// 際に呼ばれる。`uri`（AP ID・URL・`@user@host`・AT URI等）を解決し、既存の「開く」機能
/// （`handlers::open_target::resolve_open_target`、カスタムAPI`POST /api/open-target`と
/// 共通、ローカルDBに無ければフェッチ・取り込みまで行う）でNote/Userのどちらかを特定し、
/// 本家Misskey準拠の`{type, object}`で返す（#251続き）。
pub async fn ap_show(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<ApShowBody>,
) -> Result<Json<ApShowResponse>, ApiError> {
    use crate::handlers::open_target::{resolve_open_target, ResolvedTarget};

    let my_actor_id = me.map(|u| u.actor_id);
    Ok(Json(match resolve_open_target(&state, &body.uri).await? {
        ResolvedTarget::Actor(actor) => {
            refresh_if_remote(&state, &actor).await;
            let detailed = build_user_detailed(&state, &actor, my_actor_id).await;
            ApShowResponse::User(Box::new(detailed))
        }
        ResolvedTarget::Post(post_id) => {
            let post = state
                .posts
                .find_by_id_for_viewer(post_id, my_actor_id)
                .await
                .map_err(internal)?
                .ok_or(ApiError::NotFound("NO_SUCH_OBJECT"))?;
            ApShowResponse::Note(Box::new(build_note(&state, post, my_actor_id).await))
        }
    }))
}

// Misskey互換APIのタイムラインはMisskey本家の`specified`同様のデフォルト挙動を保つため、
// `exclude_direct`は常に`false`（自分宛のdirectは含まれる）。

/// POST /api/notes/local-timeline
pub async fn notes_local_timeline(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<TimelineBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let my_actor_id = me.map(|u| u.actor_id);
    let page = body.cursor.page(20);
    let rows = state
        .posts
        .local_timeline(my_actor_id, page.limit, page.until_id, page.since_id, false)
        .await
        .map_err(internal)?;
    Ok(Json(build_notes(&state, rows, my_actor_id).await))
}

/// POST /api/notes/timeline（ホームタイムライン。要ログイン）
pub async fn notes_home_timeline(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<TimelineBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let page = body.cursor.page(30);
    let rows = state
        .posts
        .home_timeline(
            user.actor_id,
            page.limit,
            page.until_id,
            page.since_id,
            false,
        )
        .await
        .map_err(internal)?;
    Ok(Json(build_notes(&state, rows, Some(user.actor_id)).await))
}

/// POST /api/notes/mentions（Aria等の通知画面「メンション」「指名」タブ用。要ログイン）。
/// `visibility`未指定＝メンション全般（本文中の`@username`メンション・自分への返信・自分宛
/// directのいずれか）、`visibility: "specified"`（Misskey本家の`direct`表記）指定時は自分宛
/// direct投稿のみに絞る。詳細: `docs/protocols.md` 7節。
pub async fn notes_mentions(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NotesMentionsBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let specified_only = body.visibility.as_deref() == Some("specified");
    let page = body.cursor.page(10);
    let rows = state
        .posts
        .mentions_timeline(
            user.actor_id,
            specified_only,
            page.limit,
            page.until_id,
            page.since_id,
        )
        .await
        .map_err(internal)?;
    Ok(Json(build_notes(&state, rows, Some(user.actor_id)).await))
}

/// POST /api/notes/hybrid-timeline（ソーシャルタイムライン。要ログイン、#78）
pub async fn notes_hybrid_timeline(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<TimelineBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let page = body.cursor.page(30);
    let rows = state
        .posts
        .social_timeline(
            user.actor_id,
            page.limit,
            page.until_id,
            page.since_id,
            false,
        )
        .await
        .map_err(internal)?;
    Ok(Json(build_notes(&state, rows, Some(user.actor_id)).await))
}

/// POST /api/notes/global-timeline（グローバルタイムライン、#78）
pub async fn notes_global_timeline(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<TimelineBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let my_actor_id = me.map(|u| u.actor_id);
    let page = body.cursor.page(20);
    let rows = state
        .posts
        .global_timeline(my_actor_id, page.limit, page.until_id, page.since_id, false)
        .await
        .map_err(internal)?;
    Ok(Json(build_notes(&state, rows, my_actor_id).await))
}

/// POST /api/notes/search-by-tag（Misskey互換、Ariaのハッシュタグ画面）。
pub async fn notes_search_by_tag(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NotesSearchByTagBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let tag = body.tag.trim().trim_start_matches('#').to_lowercase();
    if tag.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let my_actor_id = me.map(|u| u.actor_id);
    let page = body.cursor.page(30);
    let rows = state
        .hashtags
        .timeline(&tag, page.limit, page.until_id, page.since_id, my_actor_id)
        .await
        .map_err(internal)?;
    Ok(Json(build_notes(&state, rows, my_actor_id).await))
}

/// POST /api/notes/search（Misskey互換、Aria等）。検索対象の決定はカスタムAPI
/// （`GET /api/notes/search`）と同じ`search_post_ids_by_cursor`・検索回数制限を使う。
/// カスタムAPIと同じくログイン必須（`handlers::search`）。
pub async fn notes_search(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NotesSearchBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let mut filters = seiran_common::repository::post_search::PostSearchFilters {
        actor_id: body
            .user_id
            .as_deref()
            .map(|id| parse_id(id, "NO_SUCH_USER"))
            .transpose()?,
        server: crate::handlers::search::server_filter_from(
            body.host.as_deref(),
            &state.local_domain,
        ),
        ..Default::default()
    };
    // 時刻の指定は本家と同じ範囲にする。`rangeStartAt`/`rangeEndAt` は両端を含み、
    // `sinceDate`/`untilDate` は ID のカーソルと同じく両端を含まない。
    let at = |ms: Option<i64>| ms.and_then(chrono::DateTime::from_timestamp_millis);
    let one_ms = chrono::Duration::milliseconds(1);
    filters.narrow_time_range(
        at(body.range_start_at),
        at(body.range_end_at).map(|t| t + one_ms),
    );
    if body.cursor.since_id.is_none() {
        filters.narrow_time_range(at(body.since_date).map(|t| t + one_ms), None);
    }
    if body.cursor.until_id.is_none() {
        filters.narrow_time_range(None, at(body.until_date));
    }
    let search = crate::handlers::search::PostSearch {
        query: body.query.trim(),
        filters,
    };
    if search.query.is_empty() && search.filters.is_empty() {
        return Ok(Json(Vec::new()));
    }
    let page = body.cursor.page(30);
    let is_initial_search = page.until_id.is_none() && page.since_id.is_none();
    crate::rate_limit::check_search_rate_limit(&state, user.actor_id, is_initial_search).await?;
    let my_actor_id = Some(user.actor_id);
    let viewer = (user.actor_id, user.username.as_str());
    let ids = crate::handlers::search::search_post_ids_by_cursor(
        &state,
        &search,
        page.limit as usize,
        page.until_id,
        page.since_id,
        viewer,
    )
    .await;
    let mut rows =
        seiran_common::repository::find_visible_posts_by_ids(&state.db, &ids, my_actor_id)
            .await
            .map_err(internal)?;
    rows.sort_unstable_by_key(|p| std::cmp::Reverse(p.id));
    Ok(Json(build_notes(&state, rows, my_actor_id).await))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotesPollsVoteBody {
    pub note_id: String,
    pub choice: usize,
}

/// POST /api/notes/polls/vote — アンケート投票（Aria等、`MisskeyNotesPolls.vote`）。
/// 既存のカスタムAPI `POST /api/notes/:id/poll-vote`（`handlers::notes::poll::vote_poll`）を
/// そのまま呼び出し、成功時のレスポンスだけMisskey流（204 No Content）に整形する
/// （#252続き）。本家Misskeyは複数選択のアンケートでも1回の呼び出しにつき選択肢1つ
/// （`choice`、単数形）のみを送るため、そのまま`option_indexes: vec![choice]`へ変換する。
pub async fn notes_polls_vote(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NotesPollsVoteBody>,
) -> Response {
    let resp = crate::handlers::notes::poll::vote_poll(
        Path(body.note_id),
        user,
        State(state),
        Json(crate::handlers::notes::poll::PollVoteRequest {
            option_indexes: vec![body.choice],
        }),
    )
    .await
    .into_response();
    as_no_content(resp)
}

/// POST /api/notes/reactions/create
pub async fn reactions_create(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<ReactionCreateBody>,
) -> Response {
    let resp = crate::handlers::notes::create_reaction(
        Path(body.note_id),
        user,
        State(state),
        Json(ReactRequest {
            content: body.reaction,
        }),
    )
    .await;
    as_no_content(resp)
}

/// POST /api/notes/reactions/delete
/// Misskey は `noteId` のみを受け取る（1投稿1ユーザー1リアクションが前提のため対象の絵文字を
/// 指定する必要がない）。カスタムAPIと同じ取り消し処理（`remove_reaction`）を、内容を問わない
/// 指定（`None`）で呼ぶ（内容を先に読んでから渡すと、同時の切り替えと競合して取り消せない）。
pub async fn reactions_delete(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NoteIdBody>,
) -> Response {
    let resp =
        crate::handlers::notes::reactions::remove_reaction(&state, &user, &body.note_id, None)
            .await;
    as_no_content(resp)
}

/// POST /api/notes/delete
///
/// 自分のポストを削除する。「削除して編集再投稿」はサーバー側に専用APIを持たず、Misskey 本家と
/// 同じくクライアントが手元のノートの内容でこれを呼んだあと `notes/create` で投稿し直す。
pub async fn notes_delete(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NoteIdBody>,
) -> Response {
    let resp = crate::handlers::notes::delete_note(Path(body.note_id), user, State(state))
        .await
        .into_response();
    as_no_content(resp)
}

/// POST /api/notes/unrenote
pub async fn notes_unrenote(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NoteIdBody>,
) -> Response {
    let resp = crate::handlers::notes::delete_repost(Path(body.note_id), user, State(state))
        .await
        .into_response();
    as_no_content(resp)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserListTimelineBody {
    pub list_id: String,
    #[serde(flatten)]
    pub cursor: CursorParams,
}

/// 閲覧可能なリストを取得する（非公開リストは所有者本人のみ、カスタムAPI
/// `handlers::lists`と同じ公開範囲チェック、`NO_SUCH_LIST`）。
async fn find_viewable_list(
    state: &AppState,
    list_id: &str,
    my_actor_id: Option<i64>,
) -> Result<seiran_common::repository::ListRow, ApiError> {
    let list_id = parse_id(list_id, "NO_SUCH_LIST")?;
    let row = state
        .lists
        .find_by_id(list_id)
        .await
        .map_err(internal)?
        .ok_or(ApiError::NotFound("NO_SUCH_LIST"))?;
    if !row.is_public && my_actor_id != Some(row.owner_actor_id) {
        return Err(ApiError::NotFound("NO_SUCH_LIST"));
    }
    Ok(row)
}

/// POST /api/notes/user-list-timeline — リストタイムライン画面（Aria等）。カスタムAPI `GET /api/lists/:id/timeline`
/// （`handlers::lists::list_timeline`）と同じ`ListRepository::timeline`・公開範囲チェック
/// （非公開リストは所有者本人のみ）を使う。WebSocketの`userList`チャンネル購読は既存実装
/// （`docs/protocols.md`参照）でカバー済みで、こちらは画面を開いた際の初回一覧取得を担う。
pub async fn notes_user_list_timeline(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<UserListTimelineBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let my_actor_id = me.map(|u| u.actor_id);
    let list = find_viewable_list(&state, &body.list_id, my_actor_id).await?;
    let page = body.cursor.page(20);
    let rows = state
        .lists
        .timeline(list.id, page.limit, page.until_id, page.since_id)
        .await
        .map_err(internal)?;
    Ok(Json(build_notes(&state, rows, my_actor_id).await))
}

// ─── 通知 ────────────────────────────────────────────────────────────

/// POST /api/i/notifications
/// 自分宛ての通知を新しい順にカーソルページネーション取得する。
pub async fn i_notifications(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NotificationsBody>,
) -> Result<Json<Vec<MisskeyNotification>>, ApiError> {
    // includeTypes / userIds が空配列の場合は何もクエリしない（本家 Misskey の includeTypes の仕様に揃える）
    if body.include_types.as_ref().is_some_and(|t| t.is_empty())
        || body.user_ids.as_ref().is_some_and(|u| u.is_empty())
    {
        return Ok(Json(vec![]));
    }

    let to_kinds = |types: &Option<Vec<String>>| {
        types.as_ref().map(|types| {
            types
                .iter()
                .map(|t| super::convert::from_misskey_notification_type(t))
                .collect::<Vec<_>>()
        })
    };
    let notifier_actor_ids = body
        .user_ids
        .as_ref()
        .map(|ids| {
            ids.iter()
                .map(|id| parse_id(id, "NO_SUCH_USER"))
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;
    let filter = NotificationFilter {
        include_kinds: to_kinds(&body.include_types),
        exclude_kinds: to_kinds(&body.exclude_types),
        notifier_actor_ids,
        require_note: !body.include_noteless,
    };

    let page = body.cursor.page(10);
    let rows = state
        .notifications
        .list(
            user.actor_id,
            page.limit,
            page.until_id,
            page.since_id,
            &filter,
        )
        .await
        .map_err(internal)?;

    if body.mark_as_read {
        if let Err(e) = state.notifications.mark_all_read(user.actor_id).await {
            tracing::error!("[i/notifications] mark_all_read 失敗: {}", e);
        }
    }

    Ok(Json(build_notifications(&state, rows, user.actor_id).await))
}

/// 未読通知の件数を数える上限。表示は「99+」で足りる。
const UNREAD_NOTIFICATION_COUNT_CAP: i64 = 100;

#[derive(Serialize)]
pub struct UnreadNotificationCount {
    pub count: i64,
}

/// GET /api/notifications/unread-count
/// 未読通知の件数（seiran UI のメニュー「通知」と🔔のバッジ用）。既読にするのは通知一覧の
/// 取得（`i/notifications` の `markAsRead`）だけで、ここでは変えない。
pub async fn notifications_unread_count(
    user: AuthedUser,
    State(state): State<AppState>,
) -> Result<Json<UnreadNotificationCount>, ApiError> {
    let count = state
        .notifications
        .count_unread(user.actor_id, UNREAD_NOTIFICATION_COUNT_CAP)
        .await
        .map_err(internal)?;
    Ok(Json(UnreadNotificationCount { count }))
}

// ─── フォロー ────────────────────────────────────────────────────────

/// POST /api/following/create
/// 認証（`AuthedUser`抽出子）はターゲット解決（DB問い合わせ）より先に行われる。未認証のまま
/// 先に解決すると「このIDのユーザーは存在するか」を匿名で探索できてしまう（列挙攻撃対策）。
pub async fn following_create(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<FollowingBody>,
) -> Result<Response, ApiError> {
    let actor_id: i64 = body
        .user_id
        .parse()
        .map_err(|_| ApiError::BadRequest("INVALID_USER_ID".to_owned()))?;
    let resp = crate::handlers::follows::create_follow(
        user,
        State(state.clone()),
        Json(FollowTargetRequest {
            actor_id: Some(body.user_id),
            ..FollowTargetRequest::default()
        }),
    )
    .await
    .into_response();
    if !resp.status().is_success() {
        return Ok(resp);
    }
    Ok(misskey_user_lite_response(&state, actor_id).await)
}

/// POST /api/following/delete
pub async fn following_delete(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<FollowingBody>,
) -> Result<Response, ApiError> {
    let actor_id: i64 = body
        .user_id
        .parse()
        .map_err(|_| ApiError::BadRequest("INVALID_USER_ID".to_owned()))?;
    let resp = crate::handlers::follows::delete_follow(
        user,
        State(state.clone()),
        Json(FollowTargetRequest {
            actor_id: Some(body.user_id),
            ..FollowTargetRequest::default()
        }),
    )
    .await
    .into_response();
    if !resp.status().is_success() {
        return Ok(resp);
    }
    Ok(misskey_user_lite_response(&state, actor_id).await)
}

/// `following/create`・`following/delete`成功時に返す`UserLite`。本家Misskeyはこれらを
/// 204ではなく対象ユーザーの`UserLite`で応答する仕様で、misskey_dartの
/// `MisskeyFollowing.create`/`delete`は`post<Map<String, dynamic>>`で直接キャストする
/// （204 No Contentのまま返すと、空ボディがJSONデコードで文字列扱いになり
/// `type 'String' is not a subtype of type 'FutureOr<Map<String, dynamic>>'`で
/// クライアント側が例外落ちする）。
async fn misskey_user_lite_response(state: &AppState, actor_id: i64) -> Response {
    match state.actors.find_by_id(actor_id).await {
        Ok(Some(actor)) => {
            let lite: MisskeyUserLite = build_user_detailed(state, &actor, None).await.lite;
            Json(lite).into_response()
        }
        _ => StatusCode::NO_CONTENT.into_response(),
    }
}

/// フォロー一覧の向き（`users/following`・`users/followers`）。
#[derive(Clone, Copy)]
enum FollowDirection {
    /// 指定ユーザーがフォローしている相手の一覧。
    Following,
    /// 指定ユーザーをフォローしている相手の一覧。
    Followers,
}

/// `users/following`・`users/followers` 共通。カスタムAPI（`handlers::users::user_following`/
/// `user_followers`）と同じ `list_following`/`list_followers` を使い、Misskey本家の
/// `Following` エンティティ形状に変換する。アクターごとに`find_by_id`+`build_user_detailed`
/// （計4クエリ）を呼ぶと limit=100件で最大400クエリになるN+1だったため、一括取得する（#81改善）。
async fn follow_relations(
    state: &AppState,
    me: Option<AuthedUser>,
    body: UserCursorBody,
    direction: FollowDirection,
) -> Result<Json<Vec<MisskeyFollowRelation>>, ApiError> {
    let my_actor_id = me.map(|u| u.actor_id);
    let actor_id = parse_id(&body.user_id, "USER_NOT_FOUND")?;
    let page = body.cursor.page(10);
    let rows: Vec<FollowListRow> = match direction {
        FollowDirection::Following => {
            state
                .follows
                .list_following(
                    actor_id,
                    my_actor_id,
                    page.limit,
                    page.until_id,
                    page.since_id,
                )
                .await
        }
        FollowDirection::Followers => {
            state
                .follows
                .list_followers(
                    actor_id,
                    my_actor_id,
                    page.limit,
                    page.until_id,
                    page.since_id,
                )
                .await
        }
    }
    .map_err(internal)?;

    let actor_ids: Vec<i64> = rows.iter().map(|r| r.actor_id).collect();
    let actors = state
        .actors
        .find_by_ids(&actor_ids)
        .await
        .map_err(internal)?;
    let mut detailed_by_id = build_users_detailed(state, &actors, my_actor_id).await;

    rows.into_iter()
        .map(|r| {
            let other = detailed_by_id
                .remove(&r.actor_id)
                .ok_or(ApiError::NotFound("USER_NOT_FOUND"))?;
            let (followee_id, follower_id, followee, follower) = match direction {
                FollowDirection::Following => (r.actor_id, actor_id, Some(other), None),
                FollowDirection::Followers => (actor_id, r.actor_id, None, Some(other)),
            };
            Ok(MisskeyFollowRelation {
                id: r.follow_id.to_string(),
                created_at: r.created_at.to_rfc3339(),
                followee_id: followee_id.to_string(),
                follower_id: follower_id.to_string(),
                followee,
                follower,
            })
        })
        .collect::<Result<Vec<_>, ApiError>>()
        .map(Json)
}

/// POST /api/users/following — 指定ユーザーのフォロー中一覧（Misskey互換、#81）。
pub async fn users_following(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<UserCursorBody>,
) -> Result<Json<Vec<MisskeyFollowRelation>>, ApiError> {
    follow_relations(&state, me, body, FollowDirection::Following).await
}

/// POST /api/users/followers — 指定ユーザーのフォロワー一覧（Misskey互換、#81）。
pub async fn users_followers(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<UserCursorBody>,
) -> Result<Json<Vec<MisskeyFollowRelation>>, ApiError> {
    follow_relations(&state, me, body, FollowDirection::Followers).await
}

/// POST /api/notes/reactions — リアクションを付けたユーザー一覧（Misskey互換、#81）。
/// `type` を指定するとその種別だけ、省略すると全種別を返す。
/// Ariaで絵文字リアクションを長押しした際に呼ばれる。カスタムAPI
/// `GET /api/notes/:id/reactions/:content/actors`（`handlers::notes::reaction_actors`）と
/// 同じ `actors_for_reaction` を使う。投稿の可視性チェックも同様。
pub async fn notes_reactions(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<NotesReactionsBody>,
) -> Result<Json<Vec<MisskeyNoteReaction>>, ApiError> {
    let my_actor_id = me.map(|u| u.actor_id);
    let note_id = parse_id(&body.note_id, "NOTE_NOT_FOUND")?;

    state
        .posts
        .find_by_id_for_viewer(note_id, my_actor_id)
        .await
        .map_err(internal)?
        .ok_or(ApiError::NotFound("NOTE_NOT_FOUND"))?;

    let limit = body.limit.unwrap_or(10).clamp(1, 100);

    let actors = state
        .reactions
        .actors_for_reaction(note_id, body.reaction_type.as_deref(), my_actor_id, limit)
        .await
        .map_err(internal)?;

    Ok(Json(
        actors
            .into_iter()
            .map(|a| MisskeyNoteReaction {
                id: a.reaction_id.to_string(),
                created_at: a.reaction_created_at.to_rfc3339(),
                user: user_lite(
                    ActorSummary {
                        id: a.id,
                        username: &a.username,
                        domain: &a.domain,
                        actor_type: &a.actor_type,
                        display_name: a.display_name.as_deref(),
                        avatar_url: a.avatar_url.as_deref(),
                    },
                    &state.local_domain,
                ),
                kind: a.content,
            })
            .collect(),
    ))
}

/// POST /api/users/reactions — プロフィール「リアクション」タブ（Aria等）。
/// カスタムAPI側のプロフィール混合フィード（`handlers::users::user_posts`）と同じ
/// `reactions_by_actor_for_feed` を使い、対象ノートは`fetch_referenced_notes`と同じ
/// 一括取得・可視性フィルタで埋め込む。対象ノートが削除済み・非公開等で取得できない行は
/// （本家Misskeyも閲覧不可なノートへのリアクションは返さないため）結果から除外する。
pub async fn users_reactions(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<UserCursorBody>,
) -> Result<Json<Vec<MisskeyUserReaction>>, ApiError> {
    let my_actor_id = me.map(|u| u.actor_id);
    let actor_id = parse_id(&body.user_id, "USER_NOT_FOUND")?;
    let actor = state
        .actors
        .find_by_id(actor_id)
        .await
        .map_err(internal)?
        .ok_or(ApiError::NotFound("USER_NOT_FOUND"))?;

    let rows = state
        .reactions
        .reactions_by_actor_for_feed(actor_id, my_actor_id, body.cursor.page(10), true)
        .await
        .map_err(internal)?;

    let mut post_ids: Vec<i64> = rows.iter().map(|r| r.post_id).collect();
    post_ids.sort_unstable();
    post_ids.dedup();
    let notes_by_id = super::convert::fetch_referenced_notes(&state, &post_ids, my_actor_id).await;
    let user = build_user_detailed(&state, &actor, my_actor_id).await.lite;

    Ok(Json(
        rows.into_iter()
            .filter_map(|r| {
                let note = notes_by_id.get(&r.post_id)?.clone();
                Some(MisskeyUserReaction {
                    id: r.id.to_string(),
                    created_at: r.created_at.to_rfc3339(),
                    user: user.clone(),
                    kind: r.content,
                    note,
                })
            })
            .collect(),
    ))
}

/// POST /api/stats。ローカルの投稿数・ユーザー数のみ実数を返す（#251）。退会済みユーザー
/// （`actors.withdrawn_at`）・削除済みポスト（`posts.deleted_at`）・リモートポストは集計
/// 対象外。`instances`（既知フェディバースサーバー数）・`driveUsageLocal`/`driveUsageRemote`
/// は未実装のため引き続き0を返す（キー自体を省略すると`misskey_dart`が必須フィールド
/// 欠落として例外を投げるため、値が0でもキーは揃える）。リモートを一切集計しないため
/// `notesCount`/`usersCount`と`originalNotesCount`/`originalUsersCount`は常に同値になる。
pub async fn stats(State(state): State<AppState>) -> Result<Json<MisskeyStats>, ApiError> {
    let (notes_count, users_count) = seiran_common::repository::post::local_stats(&state.db)
        .await
        .map_err(internal)?;

    Ok(Json(MisskeyStats {
        notes_count,
        original_notes_count: notes_count,
        users_count,
        original_users_count: users_count,
        ..MisskeyStats::default()
    }))
}

/// 未実装のMisskey機能（お知らせ・ハイライト`users/featured-notes`・クリップ・
/// ページ・Play・ギャラリー）用の共通スタブ。本文は検証せず無視し、常に空配列を返す
/// （#251、Aria非互換修正）。これらの機能自体が存在しない/エンドポイントが無いと
/// `misskey_dart`が404として例外を投げ、プロフィール等の該当タブがエラー表示になる
/// （Aria）。「リスト」は`users_lists_list`が実データを返すため対象外。
pub async fn empty_list_stub(
    body: Option<Json<serde_json::Value>>,
) -> Json<Vec<serde_json::Value>> {
    let _ = body;
    Json(Vec::new())
}

// ─── ドライブ（Misskey互換、Mewk対応） ──────────────────────────────────

/// `POST /api/drive/files` のリクエストボディ。seiranのドライブにフォルダ概念が無いため
/// `folderId` は無視し、どのフォルダを指定されてもアップロード者自身の全ファイル
/// （ルート相当）を返す（Mewk作者と合意済みのいい加減な互換実装）。
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DriveFilesBody {
    pub folder_id: Option<String>,
    #[serde(flatten)]
    pub cursor: CursorParams,
}

/// POST /api/drive/files
pub async fn drive_files_list(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<DriveFilesBody>,
) -> Result<Json<Vec<crate::handlers::drive::DriveFileResponse>>, ApiError> {
    let _ = body.folder_id;
    let page = body.cursor.page(10);
    let rows = state
        .media_files
        .list_by_uploader(user.actor_id, page.limit, page.until_id, page.since_id)
        .await
        .map_err(internal)?;
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let sensitive =
        seiran_common::repository::media_file::drive_sensitive_ids(&state.db, user.actor_id, &ids)
            .await
            .map_err(internal)?;
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        let is_sensitive = sensitive.contains(&row.id);
        out.push(crate::handlers::drive::to_drive_file_response(&state, row, is_sensitive).await);
    }
    Ok(Json(out))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFileIdBody {
    pub file_id: String,
}

/// POST /api/drive/files/show。自分がアップロードしたファイルのみ参照できる。
pub async fn drive_files_show(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<DriveFileIdBody>,
) -> Result<Json<crate::handlers::drive::DriveFileResponse>, ApiError> {
    let id = parse_id(&body.file_id, "NO_SUCH_FILE")?;
    let record = state
        .media_files
        .find_by_id(id)
        .await
        .map_err(internal)?
        .filter(|r| r.uploaded_by_actor_id == Some(user.actor_id))
        .ok_or(ApiError::NotFound("NO_SUCH_FILE"))?;
    let is_sensitive =
        seiran_common::repository::media_file::drive_sensitive_ids(&state.db, user.actor_id, &[id])
            .await
            .map_err(internal)?
            .contains(&id);
    Ok(Json(
        crate::handlers::drive::to_drive_file_response(&state, &record, is_sensitive).await,
    ))
}

/// `POST /api/drive/files/update` のリクエストボディ。`isSensitive`（ドライブ上の NSFW 指定）
/// だけを保存する。`folderId`・`name`・`comment`はseiranに保存先が無い（フォルダ非対応、
/// ファイル名は非永続、コメントの概念も無い）ため、存在・所有権だけ検証して中身は
/// 無視する（Aria等の「フォルダ間移動」操作を失敗させずルートに留め置く、
/// フォルダ合意実装と同じ方針）。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFileUpdateBody {
    pub file_id: String,
    pub is_sensitive: Option<bool>,
}

/// POST /api/drive/files/update
pub async fn drive_files_update(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<DriveFileUpdateBody>,
) -> Result<Json<crate::handlers::drive::DriveFileResponse>, ApiError> {
    let id = parse_id(&body.file_id, "NO_SUCH_FILE")?;
    let record = state
        .media_files
        .find_by_id(id)
        .await
        .map_err(internal)?
        .filter(|r| r.uploaded_by_actor_id == Some(user.actor_id))
        .ok_or(ApiError::NotFound("NO_SUCH_FILE"))?;
    // 投稿済みの添付には影響しない（投稿の NSFW 指定は添付した時点で写し取る）。
    let is_sensitive = match body.is_sensitive {
        Some(v) => {
            seiran_common::repository::media_file::set_drive_sensitive(
                &state.db,
                user.actor_id,
                id,
                v,
            )
            .await
            .map_err(internal)?;
            v
        }
        None => seiran_common::repository::media_file::drive_sensitive_ids(
            &state.db,
            user.actor_id,
            &[id],
        )
        .await
        .map_err(internal)?
        .contains(&id),
    };
    Ok(Json(
        crate::handlers::drive::to_drive_file_response(&state, &record, is_sensitive).await,
    ))
}

/// POST /api/drive/files/attached-notes。自分がアップロードしたファイルのみ対象。
pub async fn drive_files_attached_notes(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<DriveFileIdBody>,
) -> Result<Json<Vec<MisskeyNote>>, ApiError> {
    let id = parse_id(&body.file_id, "NO_SUCH_FILE")?;
    state
        .media_files
        .find_by_id(id)
        .await
        .map_err(internal)?
        .filter(|r| r.uploaded_by_actor_id == Some(user.actor_id))
        .ok_or(ApiError::NotFound("NO_SUCH_FILE"))?;

    let post_ids = seiran_common::repository::find_post_ids_by_media_file_id(&state.db, id)
        .await
        .map_err(internal)?;
    let rows = seiran_common::repository::find_visible_posts_by_ids(
        &state.db,
        &post_ids,
        Some(user.actor_id),
    )
    .await
    .map_err(internal)?;
    Ok(Json(build_notes(&state, rows, Some(user.actor_id)).await))
}

/// Misskey互換`DriveFolder`。seiranはフォルダを永続化しない（下記ハンドラ群参照）ため、
/// どの値も呼び出し時にその場で組み立てる。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MisskeyDriveFolder {
    pub id: String,
    pub created_at: String,
    pub name: String,
    pub parent_id: Option<String>,
}

/// POST /api/drive/folders。seiranのドライブにフォルダ概念が無いため常に空配列
/// （ルート直下に何も無い状態として振る舞う。Mewk作者と合意済み）。
pub async fn drive_folders_list(
    body: Option<Json<serde_json::Value>>,
) -> Json<Vec<serde_json::Value>> {
    let _ = body;
    Json(Vec::new())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFolderShowBody {
    pub folder_id: String,
}

/// POST /api/drive/folders/show。フォルダを永続化していないため、指定された`folderId`を
/// そのまま折り返すダミーの`DriveFolder`で常に成功させる（Mewk作者と合意済みのいい加減な
/// 互換実装：フォルダ作成は常に成功、中身は常にルート＝全ファイル）。
pub async fn drive_folders_show(
    user: AuthedUser,
    Json(body): Json<DriveFolderShowBody>,
) -> Json<MisskeyDriveFolder> {
    let _ = user;
    Json(MisskeyDriveFolder {
        id: body.folder_id,
        created_at: chrono::Utc::now().to_rfc3339(),
        name: "Drive".to_owned(),
        parent_id: None,
    })
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct DriveFolderCreateBody {
    pub name: Option<String>,
    pub parent_id: Option<String>,
}

/// POST /api/drive/folders/create。何も永続化せず、その場で生成したIDを含む
/// `DriveFolder`を返して常に成功させる（Mewk作者と合意済み。フォルダ階層自体を
/// 持たないため、以降`drive/folders/show`に同じIDを渡しても一貫した中身は返せないが、
/// 用途（添付整理用のラベル）上クライアント側がそれを気にする場面は無いとの合意）。
pub async fn drive_folders_create(
    user: AuthedUser,
    Json(body): Json<DriveFolderCreateBody>,
) -> Json<MisskeyDriveFolder> {
    let _ = user;
    Json(MisskeyDriveFolder {
        id: seiran_common::generate_snowflake_id(chrono::Utc::now()).to_string(),
        created_at: chrono::Utc::now().to_rfc3339(),
        name: body.name.unwrap_or_else(|| "Untitled Folder".to_owned()),
        parent_id: body.parent_id,
    })
}

/// `POST /api/notifications/create` のリクエストボディ（本家 Misskey の paramDef と同じ）。
#[derive(Deserialize)]
pub struct NotificationsCreateBody {
    pub body: String,
    pub header: Option<String>,
    pub icon: Option<String>,
}

/// 連携アプリからの通知の本文・見出しの上限（文字数）。超えた分は切り捨てる。
const APP_NOTIFICATION_BODY_MAX: usize = 3000;
const APP_NOTIFICATION_HEADER_MAX: usize = 256;
/// アイコンの URL の上限（バイト数）。
const APP_NOTIFICATION_ICON_MAX: usize = 2048;

/// 保存できる文字列にする（PostgreSQL の TEXT は NUL を受け付けない）。
fn clip_app_notification_text(text: &str, max: usize) -> String {
    text.chars().filter(|c| *c != '\0').take(max).collect()
}

/// アイコンとして表示できる URL（http/https）か。
fn is_app_notification_icon(url: &str) -> bool {
    url.len() <= APP_NOTIFICATION_ICON_MAX
        && !url.contains('\0')
        && (url.starts_with("https://") || url.starts_with("http://"))
}

/// POST /api/notifications/create
/// 連携アプリが、トークンの持ち主本人に自由な文面の通知を送る。`header` の指定が無ければ
/// アプリ名を見出しにする（本家 Misskey と同じ）。
pub async fn notifications_create(
    user: AuthedUser,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<NotificationsCreateBody>,
) -> Result<StatusCode, ApiError> {
    let header = match body.header {
        Some(header) => Some(header),
        None => {
            crate::middleware::auth::app_client_name(
                &headers,
                &state.local_auth,
                state.app_tokens.as_ref(),
            )
            .await?
        }
    }
    .map(|h| clip_app_notification_text(&h, APP_NOTIFICATION_HEADER_MAX));
    let text = clip_app_notification_text(&body.body, APP_NOTIFICATION_BODY_MAX);
    let icon = body.icon.filter(|url| is_app_notification_icon(url));

    let id = seiran_common::generate_snowflake_id(chrono::Utc::now());
    let created = state
        .notifications
        .insert_app(
            id,
            user.actor_id,
            &NewAppNotification {
                body: &text,
                header: header.as_deref(),
                icon: icon.as_deref(),
            },
        )
        .await
        .map_err(internal)?;
    if !created {
        return Err(ApiError::TooManyRequests(
            "NOTIFICATION_RATE_LIMITED",
            Some(60),
        ));
    }
    // 中身は載せない。受け手はこれを合図に通知一覧を読み直す。
    state.stream_hub.publish_event(
        std::collections::HashSet::from([user.actor_id]),
        "app",
        serde_json::json!({}),
    );
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UsersListsListBody {
    pub user_id: Option<String>,
}

/// `ListRow`群を、メンバー一覧付き`MisskeyUserList`へ組み立てる（`users_lists_list`・
/// `users_lists_show`共通）。メンバーは全リスト分を1クエリで取得する。
async fn build_misskey_user_lists(
    state: &AppState,
    rows: Vec<seiran_common::repository::ListRow>,
) -> Result<Vec<MisskeyUserList>, ApiError> {
    let list_ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    let mut members: HashMap<i64, Vec<String>> = HashMap::new();
    for (list_id, actor_id) in state
        .lists
        .member_ids_of_lists(&list_ids)
        .await
        .map_err(internal)?
    {
        members
            .entry(list_id)
            .or_default()
            .push(actor_id.to_string());
    }
    Ok(rows
        .into_iter()
        .map(|row| MisskeyUserList {
            id: row.id.to_string(),
            created_at: row.created_at.to_rfc3339(),
            user_ids: members.remove(&row.id).unwrap_or_default(),
            name: row.name,
            is_public: row.is_public,
        })
        .collect())
}

/// POST /api/users/lists/list — プロフィール「リスト」タブ・自分のリスト管理画面（Aria等）。
/// `userId`指定時はそのユーザーの公開リストのみ（本家Misskey準拠、プロフィール表示から
/// 他人のリストを覗く用途）、省略時は認証ユーザー自身の全リスト（非公開含む、自分のリスト
/// 管理画面用途）を返す。既存のカスタムAPI（`handlers::lists`）と同じ`ListRepository`を使う
/// （#251続き）。
pub async fn users_lists_list(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    body: Option<Json<UsersListsListBody>>,
) -> Result<Json<Vec<MisskeyUserList>>, ApiError> {
    let rows = match body.and_then(|Json(b)| b.user_id) {
        Some(uid) => {
            let actor_id = parse_id(&uid, "USER_NOT_FOUND")?;
            state.lists.list_public_by_owner(actor_id).await
        }
        None => {
            let me = me.ok_or(ApiError::Unauthorized("CREDENTIAL_REQUIRED"))?;
            state.lists.list_by_owner(me.actor_id).await
        }
    }
    .map_err(internal)?;
    Ok(Json(build_misskey_user_lists(&state, rows).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsersListsShowBody {
    pub list_id: String,
}

/// POST /api/users/lists/show — リストを開いた詳細画面（Aria等、`MisskeyUsersLists.show`）。
/// カスタムAPI `GET /api/lists/:id`
/// （`handlers::lists`）と同じ公開範囲チェック（非公開リストは所有者本人のみ、
/// `NO_SUCH_LIST`）を使う（#251続き）。
pub async fn users_lists_show(
    MaybeAuthedUser(me): MaybeAuthedUser,
    State(state): State<AppState>,
    Json(body): Json<UsersListsShowBody>,
) -> Result<Json<MisskeyUserList>, ApiError> {
    let my_actor_id = me.map(|u| u.actor_id);
    let list = find_viewable_list(&state, &body.list_id, my_actor_id).await?;
    build_misskey_user_lists(&state, vec![list])
        .await?
        .pop()
        .map(Json)
        .ok_or(ApiError::NotFound("NO_SUCH_LIST"))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsersListsMemberBody {
    pub list_id: String,
    pub user_id: String,
}

/// POST /api/users/lists/push — リストにユーザーを追加（Aria等のユーザーメニュー「リストに追加」）。
/// カスタムAPI `POST /api/lists/:id/members`（`handlers::lists::add_member`）をそのまま使い、
/// 成功レスポンスだけ`204 No Content`に整形する。
pub async fn users_lists_push(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<UsersListsMemberBody>,
) -> Response {
    let resp = crate::handlers::lists::add_member(
        user,
        State(state),
        Path(body.list_id),
        Json(crate::handlers::lists::AddMemberRequest {
            target: None,
            actor_id: Some(body.user_id),
        }),
    )
    .await
    .into_response();
    as_no_content(resp)
}

/// POST /api/users/lists/pull — リストからユーザーを外す。
/// カスタムAPI `DELETE /api/lists/:id/members/:actor_id`（`handlers::lists::remove_member`）を使う。
pub async fn users_lists_pull(
    user: AuthedUser,
    State(state): State<AppState>,
    Json(body): Json<UsersListsMemberBody>,
) -> Response {
    let resp = crate::handlers::lists::remove_member(
        user,
        State(state),
        Path((body.list_id, body.user_id)),
    )
    .await
    .into_response();
    as_no_content(resp)
}

#[cfg(test)]
mod tests {
    use super::CursorParams;

    fn cursor(limit: Option<i64>, since: Option<&str>, until: Option<&str>) -> CursorParams {
        CursorParams {
            limit,
            since_id: since.map(str::to_owned),
            until_id: until.map(str::to_owned),
        }
    }

    #[test]
    fn page_clamps_limit_and_uses_default() {
        assert_eq!(cursor(None, None, None).page(20).limit, 20);
        assert_eq!(cursor(Some(0), None, None).page(20).limit, 1);
        assert_eq!(cursor(Some(-5), None, None).page(20).limit, 1);
        assert_eq!(cursor(Some(1000), None, None).page(20).limit, 100);
    }

    #[test]
    fn page_ignores_non_numeric_ids() {
        let page = cursor(None, Some("abc"), Some("123")).page(10);
        assert_eq!(page.since_id, None);
        assert_eq!(page.until_id, Some(123));
    }

    #[test]
    fn cursor_params_deserialize_from_misskey_camel_case_body() {
        let body: super::TimelineBody =
            serde_json::from_value(serde_json::json!({"limit": 5, "untilId": "42"})).unwrap();
        let page = body.cursor.page(20);
        assert_eq!(
            (page.limit, page.until_id, page.since_id),
            (5, Some(42), None)
        );
    }
}
