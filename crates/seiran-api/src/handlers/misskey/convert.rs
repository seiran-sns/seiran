//! `seiran_common::repository` の DTO（`TimelinePost`/`Actor`）から Misskey 形式の
//! レスポンス型へ変換する。DB アクセスは既存の `handlers::notes` の一括フェッチ関数
//! （`fetch_attachments_map`/`fetch_reactions_map`）を再利用する。Misskey 固有の
//! renote数/reply数（`renoteCount`/`repliesCount`）は `TimelinePost.repost_count`/
//! `reply_count`（`posts` テーブルの非正規化カウンタ）をそのまま使う。

use std::collections::{BTreeMap, HashMap};

use seiran_common::repository::{
    note_extras, Actor, NotificationRow, RemoteInstanceMeta, TimelinePost,
};

use crate::handlers::notes::delivery::at_uri_to_bsky_app_url;
use crate::handlers::notes::dto::build_instance_info;
use crate::handlers::notes::{
    build_instance_cache, fetch_attachments_map, fetch_reactions_map,
    resolve_mention_facets_in_place, AttachmentResponse, ReactionSummary,
};
use crate::AppState;

use super::types::{
    MisskeyAppNotification, MisskeyDriveFile, MisskeyDriveFileProperties, MisskeyMeDetailed,
    MisskeyNote, MisskeyNotification, MisskeyPoll, MisskeyPollChoice, MisskeyUserDetailed,
    MisskeyUserLite, MisskeyUserRelations,
};

/// 認証中アクターの回答選択肢を post_id → 選択肢indexes の形で一括取得する。
/// `handlers::notes::queries::attach_poll_votes` の Misskey 版（`MisskeyNote` はレスポンス
/// 組み立て後に `serde_json::Value` を書き換えられる構造ではないため、`to_misskey_note` へ
/// 渡す前段でまとめて引く）。
async fn fetch_poll_votes_map(
    db: &sqlx::PgPool,
    post_ids: &[i64],
    my_actor_id: Option<i64>,
) -> HashMap<i64, Vec<i32>> {
    let (Some(actor_id), false) = (my_actor_id, post_ids.is_empty()) else {
        return HashMap::new();
    };
    let rows = note_extras::poll_votes_by_actor(db, actor_id, post_ids)
        .await
        .unwrap_or_default();
    let mut votes: HashMap<i64, Vec<i32>> = HashMap::new();
    for (post_id, option_index) in rows {
        votes.entry(post_id).or_default().push(option_index);
    }
    votes
}

/// `posts.poll`（`normalize_ap_poll`/ローカル投稿作成時（`creation.rs`）と同じ形、
/// `{"multiple": bool, "options": [{"name", "votes"}], "endTime": str|null, ...}`）を
/// Misskey 本家の `Poll` エンティティへ変換する。`voted_indexes` は認証中アクターが
/// 投票済みの選択肢index一覧（未認証・未投票なら空スライス）。
fn to_misskey_poll(poll: &serde_json::Value, voted_indexes: &[i32]) -> Option<MisskeyPoll> {
    let options = poll["options"].as_array()?;
    let choices = options
        .iter()
        .enumerate()
        .map(|(i, o)| MisskeyPollChoice {
            is_voted: voted_indexes.contains(&(i as i32)),
            text: o["name"].as_str().unwrap_or_default().to_owned(),
            votes: o["votes"].as_i64().unwrap_or(0),
        })
        .collect();
    Some(MisskeyPoll {
        expires_at: poll["endTime"].as_str().map(str::to_owned),
        multiple: poll["multiple"].as_bool().unwrap_or(false),
        choices,
    })
}

/// `UserLite`の組み立てに使う、表示用アクター要約（`Actor`・`TimelinePost`・`ReactorInfo`等の
/// 各行から必要な値だけを借りる）。
pub struct ActorSummary<'a> {
    pub id: i64,
    pub username: &'a str,
    pub domain: &'a str,
    /// `actors.actor_type`（`"local"`ならローカル扱い）。
    pub actor_type: &'a str,
    pub display_name: Option<&'a str>,
    pub avatar_url: Option<&'a str>,
}

/// `local_domain`はアバターURLのフォールバック組み立てにのみ使う。
pub fn user_lite(actor: ActorSummary<'_>, local_domain: &str) -> MisskeyUserLite {
    let is_local = actor.actor_type == "local";
    MisskeyUserLite {
        id: actor.id.to_string(),
        username: actor.username.to_string(),
        host: if is_local {
            None
        } else {
            Some(actor.domain.to_string())
        },
        name: actor.display_name.map(|s| s.to_string()),
        avatar_url: actor.avatar_url.map(str::to_string).or_else(|| {
            is_local.then(|| seiran_common::avatar::fallback_avatar_url(local_domain, actor.id))
        }),
        is_bot: false,
        is_cat: false,
        emojis: BTreeMap::new(),
        instance: None,
    }
}

/// `MisskeyUserDetailed.uri`/`.url`用に、リモートアクターのAP Actor ID／人間向け
/// プロフィールURLを算出する（`handlers::notes::dto`の`remoteProfileUrl`算出と同じ方針、
/// AP優先・無ければBsky `at_did`→bsky.app URLへフォールバック）。ローカルは両方`None`。
/// 引数を`Actor`丸ごとではなく必要な3値だけにしているのは単体テストを書きやすくするため。
fn remote_user_uri_url(
    actor_type: &str,
    ap_uri: Option<&str>,
    at_did: Option<&str>,
) -> (Option<String>, Option<String>) {
    if actor_type == "local" {
        return (None, None);
    }
    let uri = ap_uri.map(str::to_owned);
    let url = uri
        .clone()
        .or_else(|| at_did.map(|did| format!("https://bsky.app/profile/{did}")));
    (uri, url)
}

/// 自分自身 (`/api/i`) または他者 (`/api/users/show`) の `UserDetailed` を組み立てる。
/// 単一アクター用。一覧（`users/following`・`users/followers`等）で複数アクター分を
/// 組み立てる場合は、アクターごとに4クエリ発行するN+1を避けるため`build_users_detailed`
/// を使うこと。`viewer_actor_id` はログイン中の閲覧者（`None`なら未ログインまたは
/// 自分自身専用エンドポイント`/api/i`用途、この場合`isFollowing`等のキー自体を省略する）。
pub async fn build_user_detailed(
    state: &AppState,
    actor: &Actor,
    viewer_actor_id: Option<i64>,
) -> MisskeyUserDetailed {
    let mut map = build_users_detailed(state, std::slice::from_ref(actor), viewer_actor_id).await;
    map.remove(&actor.id).unwrap_or_else(|| {
        // 通常到達しない（アクター自身の行を渡しているため）。バッチクエリが
        // 何らかの理由で行を返さなかった場合のフォールバック。
        let mut lite = user_lite(
            ActorSummary {
                id: actor.id,
                username: &actor.username,
                domain: &actor.domain,
                actor_type: &actor.actor_type,
                display_name: actor.display_name.as_deref(),
                avatar_url: None,
            },
            &state.local_domain,
        );
        lite.emojis = to_misskey_emojis(None, actor.emoji_map.as_ref());
        let (uri, url) = remote_user_uri_url(
            &actor.actor_type,
            actor.ap_uri.as_deref(),
            actor.at_did.as_deref(),
        );
        MisskeyUserDetailed {
            lite,
            created_at: chrono::Utc::now().to_rfc3339(),
            description: actor.bio.clone(),
            banner_url: None,
            uri,
            url,
            is_locked: actor.is_locked,
            is_silenced: false,
            is_suspended: false,
            notes_count: 0,
            followers_count: 0,
            following_count: 0,
            followers_visibility: "public".to_string(),
            following_visibility: "public".to_string(),
            relations: None,
        }
    })
}

/// `build_user_detailed`の一括版。`actors`のアクターID一覧に対して、アバター/作成日時・
/// 投稿数・フォロワー数・フォロー数をそれぞれ1クエリ（計4クエリ）で取得する。
/// `users/following`・`users/followers`のような一覧系エンドポイントで、アクター件数分
/// クエリが増えるN+1を避けるために使う。戻り値は`actor.id`をキーとするマップ
/// （入力の順序は保持しない。呼び出し側で元の順序に並べ直すこと）。`viewer_actor_id`は
/// `build_user_detailed`と同じ意味（`Some`の場合のみ`relations`一括計算を行う）。
pub async fn build_users_detailed(
    state: &AppState,
    actors: &[Actor],
    viewer_actor_id: Option<i64>,
) -> HashMap<i64, MisskeyUserDetailed> {
    if actors.is_empty() {
        return HashMap::new();
    }
    let ids: Vec<i64> = actors.iter().map(|a| a.id).collect();

    // 閲覧者との関係情報（isFollowing/isFollowed/isBlocking/isBlocked/isMuted/
    // isRenoteMuted）。viewer_actor_id が無ければ一切計算せず relations は常に None。
    let relations_by_id: HashMap<i64, MisskeyUserRelations> = match viewer_actor_id {
        Some(vid) => {
            let (fwd, rev, blocks, muted, renote_muted) = tokio::join!(
                state.follows.find_statuses_among(vid, &ids),
                state.follows.find_statuses_by_followers_among(vid, &ids),
                state.blocks.find_relationships_among(vid, &ids),
                state.mutes.list_muted_among(vid, &ids),
                state.repost_mutes.list_muted_among(vid, &ids),
            );
            let fwd = fwd.unwrap_or_default();
            let rev = rev.unwrap_or_default();
            let blocks = blocks.unwrap_or_default();
            let muted = muted.unwrap_or_default();
            let renote_muted = renote_muted.unwrap_or_default();
            ids.iter()
                .map(|&id| {
                    let fwd_status = fwd.get(&id).map(String::as_str);
                    let (is_blocking, is_blocked) =
                        blocks.get(&id).copied().unwrap_or((false, false));
                    (
                        id,
                        MisskeyUserRelations {
                            is_following: fwd_status == Some("accepted"),
                            is_followed: rev.get(&id).map(String::as_str) == Some("accepted"),
                            has_pending_follow_request_from_you: fwd_status == Some("pending"),
                            has_pending_follow_request_to_you: rev.get(&id).map(String::as_str)
                                == Some("pending"),
                            is_blocking,
                            is_blocked,
                            is_muted: muted.contains(&id),
                            is_renote_muted: renote_muted.contains(&id),
                        },
                    )
                })
                .collect()
        }
        None => HashMap::new(),
    };

    // 件数は actors の非正規化カラムを読む（`docs/database.md`「非正規化カウンタ」）。
    let mut profile_by_id: HashMap<i64, seiran_common::repository::actor::ActorMediaCountsRow> =
        seiran_common::repository::actor::media_and_counts_for_actors(&state.db, &ids)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| (r.id, r))
            .collect();

    actors
        .iter()
        .map(|actor| {
            let (created_at, avatar_url, banner_url, notes_count, followers_count, following_count) =
                match profile_by_id.remove(&actor.id) {
                    Some(r) => (
                        r.created_at,
                        r.avatar_url,
                        r.banner_url,
                        r.notes_count,
                        r.followers_count,
                        r.following_count,
                    ),
                    None => (chrono::Utc::now(), None, None, 0, 0, 0),
                };

            let mut lite = user_lite(
                ActorSummary {
                    id: actor.id,
                    username: &actor.username,
                    domain: &actor.domain,
                    actor_type: &actor.actor_type,
                    display_name: actor.display_name.as_deref(),
                    avatar_url: avatar_url.as_deref(),
                },
                &state.local_domain,
            );
            lite.emojis = to_misskey_emojis(None, actor.emoji_map.as_ref());
            let (uri, url) = remote_user_uri_url(
                &actor.actor_type,
                actor.ap_uri.as_deref(),
                actor.at_did.as_deref(),
            );

            let detailed = MisskeyUserDetailed {
                lite,
                created_at: created_at.to_rfc3339(),
                description: actor.bio.clone(),
                banner_url,
                uri,
                url,
                is_locked: actor.is_locked,
                is_silenced: false,
                is_suspended: false,
                notes_count,
                followers_count,
                following_count,
                followers_visibility: "public".to_string(),
                following_visibility: "public".to_string(),
                relations: relations_by_id.get(&actor.id).cloned(),
            };
            (actor.id, detailed)
        })
        .collect()
}

/// `/api/i` 用（`MisskeyMeDetailed`）。`build_user_detailed` に自分専用フィールドを足す。
/// 本家Misskeyの`MeDetailed`に`isFollowing`等の関係フィールドは存在しないため、常に
/// `viewer_actor_id: None`で呼び`relations`をJSON上省略させる。
pub async fn build_me_detailed(state: &AppState, actor: &Actor) -> MisskeyMeDetailed {
    let mut detailed = build_user_detailed(state, actor, None).await;

    let role = match actor.user_id {
        Some(uid) => state
            .users
            .find_role_by_user_id(uid)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| "user".to_string()),
        None => "user".to_string(),
    };

    // パブリック投稿を禁じられたロールは本家のサイレンスとして見せる（クライアントが
    // 公開範囲の選択肢から public を外す）。
    detailed.is_silenced = matches!(role.as_str(), "silence" | "quarantine");

    MisskeyMeDetailed {
        detailed,
        is_moderator: role == "admin" || role == "moderator",
        is_admin: role == "admin",
        always_mark_nsfw: false,
        careful_bot: false,
        auto_accept_followed: actor.auto_accept_followed,
    }
}

/// seiranの可視性（`unlisted`/`followers_only`/`direct`）をMisskey本家の語彙に変換する。
pub(super) fn to_misskey_visibility(v: &str) -> String {
    match v {
        "unlisted" => "home",
        "followers_only" => "followers",
        "direct" => "specified",
        _ => "public",
    }
    .to_string()
}

/// seiranのemoji_map（`:shortcode:` → URL）をMisskey Noteの`emojis`
/// （`shortcode` → URL）へ変換する。
fn to_misskey_emojis(
    post_emojis: Option<&serde_json::Value>,
    actor_emojis: Option<&serde_json::Value>,
) -> BTreeMap<String, String> {
    post_emojis
        .into_iter()
        .chain(actor_emojis)
        .filter_map(serde_json::Value::as_object)
        .flat_map(|map| map.iter())
        .filter_map(|(key, value)| {
            let url = value.as_str()?;
            let shortcode = key
                .strip_prefix(':')
                .and_then(|s| s.strip_suffix(':'))
                .unwrap_or(key);
            Some((shortcode.to_string(), url.to_string()))
        })
        .collect()
}

/// 複数ノートを Misskey 形式へ変換するのに必要な付帯情報（ノートID単位の一括取得結果）。
#[derive(Default)]
struct NoteMaterials {
    attachments: HashMap<i64, Vec<AttachmentResponse>>,
    reactions: HashMap<i64, Vec<ReactionSummary>>,
    instance_cache: HashMap<String, RemoteInstanceMeta>,
    /// 閲覧者が投票済みの選択肢index（post_id → indexes）。
    poll_votes: HashMap<i64, Vec<i32>>,
}

impl NoteMaterials {
    async fn fetch(state: &AppState, rows: &[TimelinePost], my_actor_id: Option<i64>) -> Self {
        let ids: Vec<i64> = rows.iter().map(|p| p.id).collect();
        let (attachments, reactions, instance_cache, poll_votes) = tokio::join!(
            fetch_attachments_map(&state.db, &ids),
            fetch_reactions_map(&state.db, &ids, my_actor_id),
            build_instance_cache(state, rows),
            fetch_poll_votes_map(&state.db, &ids, my_actor_id),
        );
        Self {
            attachments,
            reactions,
            instance_cache,
            poll_votes,
        }
    }
}

/// `TimelinePost`群を Misskey 形式へ変換する（参照先の埋め込みは行わない）。
/// `build_notes`・`fetch_referenced_notes`共通。
async fn convert_rows(
    state: &AppState,
    mut rows: Vec<TimelinePost>,
    my_actor_id: Option<i64>,
) -> Vec<MisskeyNote> {
    resolve_mention_facets_in_place(&state.db, &mut rows).await;
    let materials = NoteMaterials::fetch(state, &rows, my_actor_id).await;
    rows.iter()
        .map(|p| to_misskey_note(p, &state.local_domain, &materials))
        .collect()
}

fn to_misskey_note(p: &TimelinePost, local_domain: &str, materials: &NoteMaterials) -> MisskeyNote {
    let attachments = materials
        .attachments
        .get(&p.id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let reactions = materials
        .reactions
        .get(&p.id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let voted_indexes = materials
        .poll_votes
        .get(&p.id)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut user = user_lite(
        ActorSummary {
            id: p.actor_id,
            username: &p.username,
            domain: &p.domain,
            actor_type: &p.actor_type,
            display_name: p.display_name.as_deref(),
            avatar_url: p.avatar_url.as_deref(),
        },
        local_domain,
    );
    user.emojis = to_misskey_emojis(None, p.actor_emoji_map.as_ref());
    user.instance = build_instance_info(&p.actor_type, Some(&p.domain), &materials.instance_cache);

    let files: Vec<MisskeyDriveFile> = attachments
        .iter()
        .enumerate()
        .map(|(i, a)| MisskeyDriveFile {
            id: a.id.clone().unwrap_or_else(|| format!("{}-{}", p.id, i)),
            // リモート添付は media_files に対応行が無く取得できないため、投稿日時を代用する。
            created_at: a
                .media_created_at
                .clone()
                .unwrap_or_else(|| p.created_at.to_rfc3339()),
            name: format!("file{}", i),
            file_type: a.mime_type.clone(),
            md5: a.sha256.clone().unwrap_or_default(),
            size: a.size.unwrap_or(0),
            is_sensitive: a.is_sensitive,
            properties: MisskeyDriveFileProperties {
                width: (a.width > 0).then_some(a.width),
                height: (a.height > 0).then_some(a.height),
            },
            url: a.url.clone(),
            thumbnail_url: a.url.clone(),
        })
        .collect();

    let mut reactions_map: BTreeMap<String, i64> = BTreeMap::new();
    let mut reaction_emojis: BTreeMap<String, String> = BTreeMap::new();
    let mut my_reaction = None;
    for r in reactions {
        reactions_map.insert(r.emoji.clone(), r.count);
        if let Some(url) = &r.emoji_url {
            // Misskey 本家の `reactionEmojis` のキーはコロンなし shortcode
            // （例: "blob_cat"）。`reactions` のキー（":blob_cat:"）とは異なる。
            // seiran の reactions.content は ":shortcode:" 形式なので先頭末尾の ':' を除去する。
            // クライアント（Aria 等）はこのキーで reactions と reactionEmojis を突き合わせるため、
            // コロン付きのまま入れると照合が外れ画像が表示されない。
            let emoji_key = r
                .emoji
                .strip_prefix(':')
                .and_then(|s| s.strip_suffix(':'))
                .unwrap_or(&r.emoji)
                .to_string();
            reaction_emojis.insert(emoji_key, url.clone());
        }
        if r.reacted_by_me {
            my_reaction = Some(r.emoji.clone());
        }
    }

    // seiran のリポスト（repost_of_post_id）と引用（quote_of_post_id）はどちらも
    // Misskey の renoteId に統合する（型定義のコメント参照）。text は引用時のみ残す。
    let renote_id = p
        .repost_of_post_id
        .or(p.quote_of_post_id)
        .map(|i| i.to_string());
    let is_plain_repost = p.repost_of_post_id.is_some();

    // Misskey本家準拠: `uri` は ActivityPub Object ID（リモート由来のノートにのみ存在し、
    // ローカルノートでは常に null）。クライアント（Aria等）はこれの有無でノートの出自
    // （ローカル/リモート）を判定するため、ローカルノートにURLを入れると誤ってリモート
    // ノート扱いされてしまう。なお seiran はローカル投稿にも自己参照的な AP Object ID
    // （`https://{local_domain}/notes/{id}`）を常に posts.ap_object_id へ持たせている
    // （Federation送信時にIDとして使うため）ので、`post_ap_object_id` の有無だけでは
    // ローカル/リモートを判定できず、`p.actor_type` で判定する必要がある。
    // `url` は人間向けURLで、AP優先・無ければBsky（at_uri→bsky.app）にフォールバックする
    // （`dto::to_note_response`のremote_urlと同じ方針）。
    let is_local = p.actor_type == "local";
    let uri = if is_local {
        None
    } else {
        p.post_ap_object_id.clone().filter(|s| !s.is_empty())
    };
    let url = if is_local {
        None
    } else {
        uri.clone()
            .or_else(|| p.post_at_uri.as_deref().map(at_uri_to_bsky_app_url))
    };

    MisskeyNote {
        id: p.id.to_string(),
        created_at: p.created_at.to_rfc3339(),
        text: if is_plain_repost || p.body.is_empty() {
            None
        } else {
            Some(p.body.clone())
        },
        cw: p.content_warning.clone(),
        user_id: user.id.clone(),
        user,
        reply_id: p.reply_to_post_id.map(|i| i.to_string()),
        renote_id,
        visibility: to_misskey_visibility(&p.visibility),
        file_ids: files.iter().map(|f| f.id.clone()).collect(),
        files,
        tags: vec![],
        // ActivityPub投稿の絵文字は、投稿固有のタグだけでなくactor取得時の
        // emoji_mapに保持される場合がある。カスタムAPIのNoteResponseと同様に
        // 両方を統合し、Aria等のMisskeyクライアントへ画像URLを返す。
        emojis: to_misskey_emojis(p.post_emoji_map.as_ref(), p.actor_emoji_map.as_ref()),
        reactions: reactions_map,
        reaction_emojis,
        renote: None,
        reply: None,
        renote_count: p.repost_count,
        replies_count: p.reply_count,
        uri,
        url,
        my_reaction,
        poll: p
            .poll
            .as_ref()
            .and_then(|poll| to_misskey_poll(poll, voted_indexes)),
    }
}

/// `renoteId`/`replyId` が指す先のノート本体をまとめて取得し、id → `MisskeyNote` のマップを
/// 返す。`embed_referenced_notes` から、renote対象・reply対象の両方から集めたID集合を渡して
/// 呼ぶことで、同じノートが両方の対象になるケースでもDB往復・変換を1回に抑える。
/// 可視性判定はカスタムAPI側（`handlers::notes::queries::embed_renotes`）と同じ
/// `find_visible_posts_by_ids`（`post_is_visible_to`）を使う。
pub(super) async fn fetch_referenced_notes(
    state: &AppState,
    ids: &[i64],
    my_actor_id: Option<i64>,
) -> HashMap<i64, MisskeyNote> {
    let rows = seiran_common::repository::find_visible_posts_by_ids(&state.db, ids, my_actor_id)
        .await
        .unwrap_or_default();
    convert_rows(state, rows, my_actor_id)
        .await
        .into_iter()
        .filter_map(|n| n.id.parse::<i64>().ok().map(|id| (id, n)))
        .collect()
}

/// `renoteId`/`replyId` を持つノートへ、参照先ノート本体を埋め込む（型定義の
/// `MisskeyNote::renote`/`MisskeyNote::reply` コメント参照）。孫階層（埋め込んだ先が
/// さらに持つ `renoteId`/`replyId`）まで1回だけ追加で埋め込む（#251）。「引用ポストへの
/// 単純リポスト」のように、リポストがちょうど1階層を消費してしまい引用先が届かなくなる
/// ケースがあり、孫を埋めないと `misskey_dart` 等のクライアントは `renoteId` はあるのに
/// `renote` が `null` と解釈して「削除されたノート」のプレースホルダーを描画してしまう
/// （Aria）。ひ孫（3階層目）は無限再帰・多段フェッチを避けるため
/// 埋め込まない（孫として埋め込むノート自身の `renote`/`reply` は常に `None`）。
async fn embed_referenced_notes(
    state: &AppState,
    notes: &mut [MisskeyNote],
    my_actor_id: Option<i64>,
) {
    let mut ids: Vec<i64> = notes
        .iter()
        .flat_map(|n| [n.renote_id.as_deref(), n.reply_id.as_deref()])
        .flatten()
        .filter_map(|s| s.parse::<i64>().ok())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return;
    }

    let mut by_id = fetch_referenced_notes(state, &ids, my_actor_id).await;

    let mut grandchild_ids: Vec<i64> = by_id
        .values()
        .flat_map(|n| [n.renote_id.as_deref(), n.reply_id.as_deref()])
        .flatten()
        .filter_map(|s| s.parse::<i64>().ok())
        .collect();
    grandchild_ids.sort_unstable();
    grandchild_ids.dedup();
    if !grandchild_ids.is_empty() {
        let grandchildren = fetch_referenced_notes(state, &grandchild_ids, my_actor_id).await;
        for note in by_id.values_mut() {
            if let Some(rid) = note
                .renote_id
                .as_deref()
                .and_then(|s| s.parse::<i64>().ok())
            {
                note.renote = grandchildren.get(&rid).cloned().map(Box::new);
            }
            if let Some(rid) = note.reply_id.as_deref().and_then(|s| s.parse::<i64>().ok()) {
                note.reply = grandchildren.get(&rid).cloned().map(Box::new);
            }
        }
    }

    for note in notes.iter_mut() {
        if let Some(rid) = note
            .renote_id
            .as_deref()
            .and_then(|s| s.parse::<i64>().ok())
        {
            note.renote = by_id.get(&rid).cloned().map(|mut renote| {
                if is_pure_renote(note) {
                    merge_wrapper_reactions(&mut renote, note);
                }
                Box::new(renote)
            });
        }
        if let Some(rid) = note.reply_id.as_deref().and_then(|s| s.parse::<i64>().ok()) {
            note.reply = by_id.get(&rid).cloned().map(Box::new);
        }
    }
}

/// Misskey本家の `isPureRenote` と同じ判定（リノート先があり、本文・CW・添付・投票を持たない）。
/// クライアントはこの形のノートを「リノート先そのもの」として描画し、リアクションも
/// リノート先（`renote`）のものを表示する。
pub(super) fn is_pure_renote(note: &MisskeyNote) -> bool {
    note.renote_id.is_some()
        && note.text.is_none()
        && note.cw.is_none()
        && note.files.is_empty()
        && note.poll.is_none()
}

/// 純粋リノートのラッパー自身へ付いたリアクションを、埋め込むリノート先のリアクションへ合算する。
/// seiranではBskyポストをFedi方面へリポストするとFedi側からはラッパーが通常のノートに見え、
/// リアクション（Like）がラッパー宛てに届く。クライアントはリノート先のリアクションしか
/// 表示しないため、合算しないとそれらが表示される場所が無くなる。
/// `myReaction` はリノート先の値のまま変えない（リアクション操作はリノート先へ送られるため、
/// ラッパー側の値を入れると取消操作が空振りする）。frontend API 側の同じ扱いは
/// `frontend/src/lib/repostReactions.ts` の `mergeRepostReactions`。
fn merge_wrapper_reactions(renote: &mut MisskeyNote, wrapper: &MisskeyNote) {
    for (emoji, count) in &wrapper.reactions {
        *renote.reactions.entry(emoji.clone()).or_insert(0) += count;
    }
    for (key, url) in &wrapper.reaction_emojis {
        renote
            .reaction_emojis
            .entry(key.clone())
            .or_insert_with(|| url.clone());
    }
}

/// タイムライン等、複数ノートをまとめて Misskey 形式へ変換する。
pub async fn build_notes(
    state: &AppState,
    rows: Vec<TimelinePost>,
    my_actor_id: Option<i64>,
) -> Vec<MisskeyNote> {
    let mut notes = convert_rows(state, rows, my_actor_id).await;
    embed_referenced_notes(state, &mut notes, my_actor_id).await;
    notes
}

/// 単一ノートを Misskey 形式へ変換する（`/api/notes/show` 用）。
pub async fn build_note(
    state: &AppState,
    post: TimelinePost,
    my_actor_id: Option<i64>,
) -> MisskeyNote {
    build_notes(state, vec![post], my_actor_id)
        .await
        .into_iter()
        .next()
        .expect("build_notes は入力1件に対し出力1件を返す")
}

/// `notifications.type`（seiran内部の語彙）を Misskey 本家 API の `notificationTypes`
/// （`packages/backend/src/types.ts`）へ変換する。値が異なるのは `repost` → `renote`
/// のみ（Misskey は「リポスト」を「リノート」と呼ぶ）。他の種別は綴りが一致している。
/// 未知の値をそのまま通すと `Notification` の `oneOf` スキーマに一致せず、Misskey
/// 互換クライアント（Aria等）が種別を判別できず「不明」表示になる。
fn to_misskey_notification_type(kind: &str) -> String {
    match kind {
        "repost" => "renote".to_string(),
        "followRequest" => "receiveFollowRequest".to_string(),
        other => other.to_string(),
    }
}

/// Misskey の通知種別名を内部種別名へ戻す（`to_misskey_notification_type` の逆変換）。
pub fn from_misskey_notification_type(kind: &str) -> String {
    match kind {
        "renote" => "repost".to_string(),
        "receiveFollowRequest" => "followRequest".to_string(),
        other => other.to_string(),
    }
}

/// 通知一覧（`POST /api/i/notifications`）を Misskey 形式へ変換する。
/// `recipient_actor_id` は通知の宛先本人（ノートを包む際の `myReaction` 等の視点に使う）。
pub async fn build_notifications(
    state: &AppState,
    rows: Vec<NotificationRow>,
    recipient_actor_id: i64,
) -> Vec<MisskeyNotification> {
    use std::collections::{HashMap, HashSet};

    // `related_actor_id`（Move独自拡張の移転先）も同じ `MisskeyUserLite` 形で解決するため
    // notifier と同じマップに合流させる。
    let notifier_ids: Vec<i64> = rows
        .iter()
        .filter_map(|r| r.notifier_actor_id)
        .chain(rows.iter().filter_map(|r| r.related_actor_id))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let notifier_users: HashMap<i64, MisskeyUserLite> = if notifier_ids.is_empty() {
        HashMap::new()
    } else {
        seiran_common::repository::actor::lite_rows_for_actors(&state.db, &notifier_ids)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|r| {
                let mut lite = user_lite(
                    ActorSummary {
                        id: r.id,
                        username: &r.username,
                        domain: &r.domain,
                        actor_type: &r.actor_type,
                        display_name: r.display_name.as_deref(),
                        avatar_url: r.avatar_url.as_deref(),
                    },
                    &state.local_domain,
                );
                lite.emojis = to_misskey_emojis(None, r.emoji_map.as_ref());
                (r.id, lite)
            })
            .collect()
    };

    // "repost"（Misskey API では "renote"）通知の note_id は、本文を持たないリポストラッパー
    // 投稿自体を指す。Misskey本家（`NotificationEntityService#packInternal`）はこのラッパーを
    // 素朴に note pack するだけで、リポスト元の埋め込み（`note.renote`）は通常のノートpack処理
    // （このファイル内 `embed_referenced_notes`、SQLで可視性チェック済み）に任せている。ここでも同様に
    // ラッパー投稿自体には独自の可視性チェックをかけない（Fedi受信時はFollowers限定になりうるが、
    // 通知は既に受信者向けに絞られたエントリであり、ラッパーの可視性で note 全体を握りつぶすと
    // リポスト元が public でも `note`/`note.renote` の入れ子構造ごと壊れ、Misskey互換クライアント
    // （Aria等）がRenoteとして描画できず「不明」表示になる）。
    let repost_wrapper_ids: HashSet<i64> = rows
        .iter()
        .filter(|r| r.kind == "repost")
        .filter_map(|r| r.note_id)
        .collect();

    // note_id は重複がありうる（同じ投稿への複数リアクション等）ため、一意な ID ごとに1回だけ、
    // 全件まとめて取得・変換する。リポストが取り消し済み（ラッパー投稿が論理削除済み）
    // でもその通知自体は残り続けるため、ラッパーは削除済みも含めて取得する。ラッパーが
    // 物理削除されて残っていない場合に備え、取り消し済みリポストの元ポストも取得しておく
    // （ラッパーの代わりに `note` にする）。
    let (wrapper_ids, regular_ids): (Vec<i64>, Vec<i64>) = rows
        .iter()
        .filter_map(|r| r.note_id)
        .chain(
            rows.iter()
                .filter(|r| r.repost_withdrawn)
                .filter_map(|r| r.repost_of_post_id),
        )
        .collect::<HashSet<_>>()
        .into_iter()
        .partition(|id| repost_wrapper_ids.contains(id));
    let (wrappers, regular) = tokio::join!(
        seiran_common::repository::find_posts_by_ids_including_deleted(&state.db, &wrapper_ids),
        seiran_common::repository::find_visible_posts_by_ids(
            &state.db,
            &regular_ids,
            Some(recipient_actor_id)
        ),
    );
    let mut posts = wrappers.unwrap_or_default();
    posts.extend(regular.unwrap_or_default());
    let notes: HashMap<i64, MisskeyNote> = build_notes(state, posts, Some(recipient_actor_id))
        .await
        .into_iter()
        .filter_map(|n| n.id.parse::<i64>().ok().map(|id| (id, n)))
        .collect();

    rows.into_iter()
        .map(|r| {
            let mut note = r
                .note_id
                .and_then(|id| notes.get(&id))
                .or_else(|| {
                    r.repost_of_post_id
                        .filter(|_| r.repost_withdrawn)
                        .and_then(|id| notes.get(&id))
                })
                .cloned();
            // ノート単位で共有キャッシュした `reactionEmojis` は投稿の「現在の」リアクション
            // 集計にすぎない。`reactions` は1人1投稿1リアクションのため、通知発生後に
            // 同じアクターが別の絵文字へ切り替えると過去の行は上書きされて消え、共有キャッシュ
            // からは解決できなくなる。通知 INSERT 時点で非正規化保存した
            // `reaction_emoji_url`（存在する場合）でこの通知固有の1エントリだけ上書きし、
            // 過去の通知でも確実に画像解決できるようにする。
            if let (Some(note), Some(reaction), Some(url)) =
                (&mut note, &r.reaction, &r.reaction_emoji_url)
            {
                // `to_misskey_note` と同様に `:shortcode:` → `shortcode` に変換する。
                let emoji_key = reaction
                    .strip_prefix(':')
                    .and_then(|s| s.strip_suffix(':'))
                    .unwrap_or(reaction)
                    .to_string();
                note.reaction_emojis.insert(emoji_key, url.clone());
            }
            MisskeyNotification {
                id: r.id.to_string(),
                created_at: r.created_at.to_rfc3339(),
                kind: to_misskey_notification_type(&r.kind),
                user_id: r.notifier_actor_id.map(|id| id.to_string()),
                user: r
                    .notifier_actor_id
                    .and_then(|id| notifier_users.get(&id).cloned()),
                note,
                reaction: r.reaction,
                reaction_emoji_url: r.reaction_emoji_url,
                related_user_id: r.related_actor_id.map(|id| id.to_string()),
                related_user: r
                    .related_actor_id
                    .and_then(|id| notifier_users.get(&id).cloned()),
                repost_withdrawn: r.repost_withdrawn,
                is_read: r.is_read,
                app: r.app_body.map(|body| MisskeyAppNotification {
                    body,
                    header: r.app_header,
                    icon: r.app_icon,
                }),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCAL_DOMAIN: &str = "seiran-beta.org";

    fn base_post() -> TimelinePost {
        TimelinePost {
            id: 1,
            body: "hello".to_string(),
            created_at: chrono::Utc::now(),
            actor_id: 100,
            username: "alice".to_string(),
            domain: LOCAL_DOMAIN.to_string(),
            display_name: None,
            actor_type: "local".to_string(),
            repost_of_post_id: None,
            quote_of_post_id: None,
            reply_to_post_id: None,
            parent_original_post_id: None,
            avatar_url: None,
            post_emoji_map: None,
            actor_emoji_map: None,
            visibility: "public".to_string(),
            deliver_fedi: false,
            deliver_bsky: false,
            mention_facets: None,
            post_ap_object_id: None,
            post_at_uri: None,
            content_warning: None,
            poll: None,
            reply_count: 0,
            quote_count: 0,
            repost_count: 0,
            content_html: None,
            reply_to_ap_uri: None,
            reply_to_ref_status: None,
            quote_of_ap_uri: None,
            quote_of_ref_status: None,
            repost_of_ap_uri: None,
            repost_of_ref_status: None,
            actor_suspended_at: None,
            bridge_of_post_id: None,
            ap_bridge_post_id: None,
            atp_bridge_post_id: None,
            thread_root_post_id: None,
            edited_at: None,
        }
    }

    #[test]
    fn note_cw_reflects_content_warning() {
        let mut p = base_post();
        p.content_warning = Some("注意".to_string());

        let note = to_misskey_note(&p, LOCAL_DOMAIN, &NoteMaterials::default());

        assert_eq!(note.cw.as_deref(), Some("注意"));
    }

    #[test]
    fn note_cw_is_none_without_content_warning() {
        let note = to_misskey_note(&base_post(), LOCAL_DOMAIN, &NoteMaterials::default());

        assert_eq!(note.cw, None);
    }

    #[test]
    fn note_files_reflect_is_sensitive() {
        let p = base_post();
        let attachment = crate::handlers::notes::dto::AttachmentResponse {
            id: None,
            url: "https://example.com/a.png".to_string(),
            mime_type: "image/png".to_string(),
            width: 100,
            height: 100,
            thumbnail_url: None,
            duration_ms: None,
            sha256: None,
            size: None,
            media_created_at: None,
            is_sensitive: true,
            is_gif: false,
            is_animated_image: false,
            blurhash: None,
        };

        let note = to_misskey_note(
            &p,
            LOCAL_DOMAIN,
            &NoteMaterials {
                attachments: HashMap::from([(p.id, vec![attachment])]),
                ..NoteMaterials::default()
            },
        );

        assert_eq!(note.files.len(), 1);
        assert!(note.files[0].is_sensitive);
    }

    #[test]
    fn note_emojis_uses_misskey_shortcode_keys_without_colons() {
        let mut p = base_post();
        p.body = "hello :blob_cat:".to_string();
        p.post_emoji_map = Some(serde_json::json!({
            ":blob_cat:": "https://example.com/blob-cat.png"
        }));

        let note = to_misskey_note(&p, LOCAL_DOMAIN, &NoteMaterials::default());

        assert_eq!(
            note.emojis.get("blob_cat").map(String::as_str),
            Some("https://example.com/blob-cat.png")
        );
        assert!(!note.emojis.contains_key(":blob_cat:"));
    }

    #[test]
    fn note_emojis_include_actor_map_for_activitypub_notes() {
        let mut p = base_post();
        p.body = ":mozu_police: hello".to_string();
        p.actor_emoji_map = Some(serde_json::json!({
            ":mozu_police:": "https://remote.example/mozu-police.png"
        }));

        let note = to_misskey_note(&p, LOCAL_DOMAIN, &NoteMaterials::default());

        assert_eq!(
            note.emojis.get("mozu_police").map(String::as_str),
            Some("https://remote.example/mozu-police.png")
        );
    }

    // 実際の投稿作成処理（handlers::notes::mod.rs）は、Federation配送のIDとして使うため
    // ローカル投稿にも常に自ドメインの `ap_object_id` を持たせる。それでも `uri`/`url` は
    // ローカルノートでは null でなければならない（非nullだとAriaがリモート扱いする）。
    #[test]
    fn local_note_has_null_uri_and_url_even_with_self_referential_ap_object_id() {
        let mut p = base_post();
        p.post_ap_object_id = Some(format!("https://{}/notes/{}", LOCAL_DOMAIN, p.id));

        let note = to_misskey_note(&p, LOCAL_DOMAIN, &NoteMaterials::default());

        assert_eq!(note.uri, None);
        assert_eq!(note.url, None);
        assert_eq!(note.user.host, None);
    }

    #[test]
    fn remote_fedi_note_uses_ap_object_id_for_uri_and_url() {
        let mut p = base_post();
        p.domain = "remote.example".to_string();
        p.actor_type = "fedi".to_string();
        p.post_ap_object_id = Some("https://remote.example/notes/xyz".to_string());

        let note = to_misskey_note(&p, LOCAL_DOMAIN, &NoteMaterials::default());

        assert_eq!(
            note.uri.as_deref(),
            Some("https://remote.example/notes/xyz")
        );
        assert_eq!(
            note.url.as_deref(),
            Some("https://remote.example/notes/xyz")
        );
        assert_eq!(note.user.host.as_deref(), Some("remote.example"));
    }

    #[test]
    fn remote_bsky_note_has_null_uri_but_bsky_app_url() {
        let mut p = base_post();
        p.domain = "bsky.social".to_string();
        p.actor_type = "bsky".to_string();
        p.post_at_uri = Some("at://did:plc:abc123/app.bsky.feed.post/xyz".to_string());

        let note = to_misskey_note(&p, LOCAL_DOMAIN, &NoteMaterials::default());

        assert_eq!(note.uri, None);
        assert_eq!(
            note.url.as_deref(),
            Some("https://bsky.app/profile/did:plc:abc123/post/xyz")
        );
    }

    // `MisskeyUserDetailed.uri`/`.url`（`/api/users/show`）はリモートユーザーでのみ埋める。
    // Ariaは `user.uri ?? user.url` で「リモートユーザーのため、情報が不完全です」バナーの
    // 表示要否を判定する。
    #[test]
    fn local_actor_has_null_uri_and_url() {
        let (uri, url) = remote_user_uri_url("local", Some("https://ignored.example/x"), None);
        assert_eq!(uri, None);
        assert_eq!(url, None);
    }

    #[test]
    fn remote_fedi_actor_uses_ap_uri_for_uri_and_url() {
        let (uri, url) = remote_user_uri_url("fedi", Some("https://remote.example/users/x"), None);
        assert_eq!(uri.as_deref(), Some("https://remote.example/users/x"));
        assert_eq!(url.as_deref(), Some("https://remote.example/users/x"));
    }

    #[test]
    fn remote_bsky_only_actor_has_null_uri_but_bsky_app_url() {
        let (uri, url) = remote_user_uri_url("bsky", None, Some("did:plc:abc123"));
        assert_eq!(uri, None);
        assert_eq!(
            url.as_deref(),
            Some("https://bsky.app/profile/did:plc:abc123")
        );
    }

    // Misskey本家クライアント（Aria等）は `note.poll` の値でアンケート有無を判定する。
    // このフィールドがMisskeyNoteに存在しないと、Fedi（Misskey）から受信したアンケート付き
    // 投稿が `/api/notes/*` 経由のタイムラインでは常にアンケート無し扱いになってしまう。
    #[test]
    fn note_poll_converts_options_and_marks_voted_choice() {
        let mut p = base_post();
        p.poll = Some(serde_json::json!({
            "multiple": false,
            "options": [
                {"name": "赤", "votes": 3},
                {"name": "青", "votes": 1}
            ],
            "endTime": "2026-09-10T00:00:00+00:00",
        }));

        let note = to_misskey_note(
            &p,
            LOCAL_DOMAIN,
            &NoteMaterials {
                poll_votes: HashMap::from([(p.id, vec![0])]),
                ..NoteMaterials::default()
            },
        );

        let poll = note.poll.expect("poll must be Some when posts.poll is set");
        assert!(!poll.multiple);
        assert_eq!(
            poll.expires_at.as_deref(),
            Some("2026-09-10T00:00:00+00:00")
        );
        assert_eq!(poll.choices.len(), 2);
        assert_eq!(poll.choices[0].text, "赤");
        assert_eq!(poll.choices[0].votes, 3);
        assert!(poll.choices[0].is_voted);
        assert_eq!(poll.choices[1].text, "青");
        assert!(!poll.choices[1].is_voted);
    }

    #[test]
    fn note_poll_is_none_without_posts_poll() {
        let note = to_misskey_note(&base_post(), LOCAL_DOMAIN, &NoteMaterials::default());
        assert!(note.poll.is_none());
    }

    #[test]
    fn notification_type_repost_maps_to_misskey_renote() {
        // Misskey本家の notificationTypes（packages/backend/src/types.ts）に "repost" は
        // 存在せず "renote" が正式名称。ここがズレるとMisskey互換クライアントが種別を
        // 判別できず「不明」表示になる。
        assert_eq!(to_misskey_notification_type("repost"), "renote");
    }

    #[test]
    fn notification_type_other_kinds_pass_through_unchanged() {
        for kind in [
            "reaction",
            "follow",
            "followRequestAccepted",
            "mention",
            "reply",
            "quote",
        ] {
            assert_eq!(to_misskey_notification_type(kind), kind);
        }
    }

    fn reaction(
        emoji: &str,
        count: i64,
        reacted_by_me: bool,
        url: Option<&str>,
    ) -> ReactionSummary {
        ReactionSummary {
            emoji: emoji.to_string(),
            count,
            reacted_by_me,
            emoji_url: url.map(str::to_string),
        }
    }

    fn note_with_reactions(p: &TimelinePost, reactions: Vec<ReactionSummary>) -> MisskeyNote {
        let materials = NoteMaterials {
            reactions: HashMap::from([(p.id, reactions)]),
            ..Default::default()
        };
        to_misskey_note(p, LOCAL_DOMAIN, &materials)
    }

    #[test]
    fn plain_repost_is_pure_renote_but_quote_is_not() {
        let mut repost = base_post();
        repost.repost_of_post_id = Some(2);
        let mut quote = base_post();
        quote.quote_of_post_id = Some(2);

        let materials = NoteMaterials::default();
        assert!(is_pure_renote(&to_misskey_note(
            &repost,
            LOCAL_DOMAIN,
            &materials
        )));
        assert!(!is_pure_renote(&to_misskey_note(
            &quote,
            LOCAL_DOMAIN,
            &materials
        )));
    }

    #[test]
    fn wrapper_reactions_are_added_to_renote_without_touching_my_reaction() {
        let mut original = base_post();
        original.id = 2;
        let mut renote = note_with_reactions(
            &original,
            vec![reaction(
                ":blob@a.example:",
                1,
                true,
                Some("https://a/blob.png"),
            )],
        );
        let mut wrapper_post = base_post();
        wrapper_post.repost_of_post_id = Some(2);
        let wrapper = note_with_reactions(
            &wrapper_post,
            vec![
                reaction(":blob@a.example:", 2, false, Some("https://a/blob.png")),
                reaction("❤️", 1, true, None),
                reaction(":cat@b.example:", 1, false, Some("https://b/cat.png")),
            ],
        );

        merge_wrapper_reactions(&mut renote, &wrapper);

        assert_eq!(renote.reactions.get(":blob@a.example:"), Some(&3));
        assert_eq!(renote.reactions.get("❤️"), Some(&1));
        assert_eq!(
            renote
                .reaction_emojis
                .get("cat@b.example")
                .map(String::as_str),
            Some("https://b/cat.png")
        );
        assert_eq!(renote.my_reaction.as_deref(), Some(":blob@a.example:"));
    }
}
