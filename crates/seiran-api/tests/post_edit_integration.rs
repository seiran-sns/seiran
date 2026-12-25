//! 投稿の編集の反映（`seiran_common::repository::post_edit`）の結合テスト。実DBで次を固定する。
//!
//! - 編集前の内容を過去の版として残し、古い編集・同じ内容の編集は反映しない。
//! - Fedi の編集は引用の件数・添付・ハッシュタグ・票まで揃えて差し替える。
//! - Bsky の編集は `at_cid` を進める。他 seiran の投稿（`seiranPost` 付き）では本文を変えない。
//! - 他 seiran の編集は、元サーバーの Note の本文と履歴で置き換える。
//! - 編集履歴は投稿自体と同じ公開範囲で読める。
//! - 自分の投稿は5分以内・1回・本文だけ編集でき、Bluesky のレコードは本文だけが変わる。
//!
//! ```sh
//! POSTGRES_USER=seiran_e2e POSTGRES_PASSWORD=seiran_e2e POSTGRES_DB=seiran_e2e DB_PORT=5433 \
//!   cargo test -p seiran-api --test post_edit_integration -- --ignored
//! ```

mod support;

use axum::http::StatusCode;
use chrono::{DateTime, Duration, Utc};
use seiran_common::atp::{upsert_bsky_post_deferring_gates, BskyPost};
use seiran_common::repository::bsky_ingest::seiran_origin_by_at_uri;
use seiran_common::repository::post_edit::{
    apply_post_edit, past_versions, EditScope, EditedText, FediEdit, PostEdit, PostEditOutcome,
};
use seiran_common::repository::post_extras::NewRemoteAttachment;
use seiran_common::seiran_post::SeiranPostVersion;
use support::{
    authed_json_request, body_json, create_fixture_local_actor, create_fixture_post,
    login_test_user, test_db_pool, test_router, unique_suffix, FixturePost,
};
use tower::ServiceExt;

fn attachment(url: &str) -> NewRemoteAttachment {
    NewRemoteAttachment {
        url: url.to_string(),
        mime_type: Some("image/png".to_string()),
        thumbnail_url: None,
        is_sensitive: false,
        is_gif: false,
    }
}

struct Edit<'a> {
    body: &'a str,
    at: DateTime<Utc>,
    quote: Option<i64>,
    poll: Option<serde_json::Value>,
    attachments: Vec<NewRemoteAttachment>,
}

async fn edit_fedi(pool: &sqlx::PgPool, post_id: i64, edit: Edit<'_>) -> PostEditOutcome {
    let empty_map = serde_json::json!({});
    let no_facets = serde_json::json!([]);
    apply_post_edit(
        pool,
        post_id,
        &PostEdit {
            edited_at: edit.at,
            text: EditedText {
                body: edit.body,
                content_html: None,
                emoji_map: &empty_map,
                mention_facets: Some(&no_facets),
            },
            scope: EditScope::Fedi(FediEdit {
                content_warning: None,
                poll: edit.poll.as_ref(),
                quote_uri: None,
                quote_of_post_id: edit.quote,
                quote_of_ap_uri: None,
                quote_of_ref_status: None,
                attachments: &edit.attachments,
                link_cards: &[],
            }),
        },
    )
    .await
    .unwrap()
}

async fn quote_count(pool: &sqlx::PgPool, id: i64) -> i64 {
    sqlx::query_scalar("SELECT quote_count::bigint FROM posts WHERE id = $1")
        .bind(id)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn fedi_edit_replaces_content_and_keeps_previous_versions() {
    let pool = test_db_pool().await;
    let author = create_fixture_local_actor(&pool, "editfedi").await;
    let fixture = |body| FixturePost {
        body,
        ..Default::default()
    };
    let quoted = create_fixture_post(&pool, author, fixture("引用元")).await;
    let post_id = create_fixture_post(&pool, author, fixture("元の本文")).await;
    let poll = |a: &str| serde_json::json!({"multiple": false, "options": [{"name": a, "votes": 0}, {"name": "B", "votes": 0}]});
    sqlx::query("UPDATE posts SET poll = $2 WHERE id = $1")
        .bind(post_id)
        .bind(poll("A"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO poll_votes (post_id, actor_id, option_index) VALUES ($1, $2, 0)")
        .bind(post_id)
        .bind(author)
        .execute(&pool)
        .await
        .unwrap();
    let votes = || async {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM poll_votes WHERE post_id = $1")
            .bind(post_id)
            .fetch_one(&pool)
            .await
            .unwrap()
    };

    let tag = format!("編集{}", unique_suffix());
    let first = Utc::now() + Duration::seconds(10);
    let outcome = edit_fedi(
        &pool,
        post_id,
        Edit {
            body: &format!("新しい本文 #{tag}"),
            at: first,
            quote: Some(quoted),
            poll: Some(poll("A")),
            attachments: vec![attachment("https://remote.invalid/1.png")],
        },
    )
    .await;
    assert_eq!(outcome, PostEditOutcome::Applied { body_changed: true });
    assert_eq!(quote_count(&pool, quoted).await, 1);
    assert_eq!(votes().await, 1, "選択肢が同じなら票は残す");
    let tagged: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM post_hashtags ph JOIN hashtags h ON h.id = ph.hashtag_id
         WHERE ph.post_id = $1",
    )
    .bind(post_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(tagged, 1);

    // 前後して届いた古い編集は捨てる。
    let stale = Edit {
        body: "古い編集",
        at: first - Duration::seconds(5),
        quote: None,
        poll: None,
        attachments: vec![],
    };
    assert_eq!(
        edit_fedi(&pool, post_id, stale).await,
        PostEditOutcome::Ignored
    );

    let second = Edit {
        body: "さらに新しい本文",
        at: first + Duration::seconds(10),
        quote: None,
        poll: Some(poll("C")),
        attachments: vec![],
    };
    assert_eq!(
        edit_fedi(&pool, post_id, second).await,
        PostEditOutcome::Applied { body_changed: true }
    );
    assert_eq!(quote_count(&pool, quoted).await, 0);
    assert_eq!(votes().await, 0, "選択肢が変わったら票を消す");

    let same = Edit {
        body: "さらに新しい本文",
        at: first + Duration::seconds(20),
        quote: None,
        poll: Some(poll("C")),
        attachments: vec![],
    };
    assert_eq!(
        edit_fedi(&pool, post_id, same).await,
        PostEditOutcome::Unchanged
    );

    let versions = past_versions(&pool, post_id).await.unwrap();
    assert_eq!(versions.len(), 2);
    assert_eq!(
        versions[0].attachments.0[0].url,
        "https://remote.invalid/1.png"
    );
    assert_eq!(versions[1].body, "元の本文");

    // 履歴は新しい順で、先頭が現在の内容。
    let app = test_router().await;
    let get = |uri: String| {
        app.clone().oneshot(
            axum::http::Request::builder()
                .uri(uri)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
    };
    let res = get(format!("/api/notes/{post_id}/versions")).await.unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let json = body_json(res).await;
    let list = json["versions"].as_array().unwrap();
    assert_eq!(list.len(), 3);
    assert_eq!(list[0]["text"], "さらに新しい本文");
    assert!(list[0]["editedAt"].is_string());
    assert!(list[0]["quote"].is_null());
    assert_eq!(list[1]["quote"]["id"], quoted.to_string(), "当時の引用元");
    assert!(list[2]["quote"].is_null());
    assert_eq!(list[2]["text"], "元の本文");
    assert!(list[2]["editedAt"].is_null());

    let res = get(format!("/api/v1/statuses/{post_id}/history"))
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let json = body_json(res).await;
    assert!(json[0]["content"].as_str().unwrap().contains("元の本文"));
    assert_eq!(json[1]["media_attachments"].as_array().unwrap().len(), 1);

    let hide = |id: i64| {
        sqlx::query("UPDATE posts SET visibility = 'followers_only' WHERE id = $1")
            .bind(id)
            .execute(&pool)
    };
    hide(quoted).await.unwrap();
    let res = get(format!("/api/notes/{post_id}/versions")).await.unwrap();
    let json = body_json(res).await;
    assert!(json["versions"][1]["quote"].is_null(), "見えない引用元");

    hide(post_id).await.unwrap();
    let res = get(format!("/api/notes/{post_id}/versions")).await.unwrap();
    assert_eq!(res.status(), StatusCode::NOT_FOUND, "見えない投稿の履歴");
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn stored_versions_are_capped_and_the_original_is_kept() {
    let pool = test_db_pool().await;
    let author = create_fixture_local_actor(&pool, "editcap").await;
    let post_id = create_fixture_post(
        &pool,
        author,
        FixturePost {
            body: "最初",
            ..Default::default()
        },
    )
    .await;
    let start = Utc::now() + Duration::seconds(10);
    for i in 0..30 {
        let body = format!("版{i}");
        let edit = Edit {
            body: &body,
            at: start + Duration::seconds(i),
            quote: None,
            poll: None,
            attachments: vec![],
        };
        edit_fedi(&pool, post_id, edit).await;
    }
    let versions = past_versions(&pool, post_id).await.unwrap();
    assert_eq!(versions.len(), 20);
    assert_eq!(versions[0].body, "版28");
    assert_eq!(versions[19].body, "最初");
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn bsky_edit_advances_cid_and_leaves_seiran_posts_to_their_origin() {
    let pool = test_db_pool().await;
    let queue = seiran_common::Messaging::local().job_queue;
    let http = reqwest::Client::new();
    let author = create_fixture_local_actor(&pool, "editbsky").await;
    let suffix = unique_suffix();
    let did = format!("did:plc:edit{suffix}");
    let plain = |text: &str| {
        serde_json::json!({
            "$type": "app.bsky.feed.post", "text": text, "createdAt": "2026-12-20T00:00:00.000Z",
        })
    };
    let seiran = |text: &str, cw: Option<&str>| {
        let mut record = plain(text);
        record["seiranPost"] = serde_json::json!({
            "body": "編集前", "emojiMap": {}, "linkCards": [], "visibility": "public",
            "attachments": [], "contentWarning": cw,
            "counterpartPostId": format!("https://example.invalid/notes/{suffix}"),
            "counterpartAuthorId": format!("https://example.invalid/users/{suffix}"),
        });
        record
    };
    let view = |rkey: &str, cid: &str, record: serde_json::Value, edited: bool| BskyPost {
        uri: format!("at://{did}/app.bsky.feed.post/{rkey}{suffix}"),
        cid: cid.to_string(),
        author_did: did.clone(),
        author_handle: "edit.bsky.invalid".to_string(),
        author_display_name: None,
        author_avatar: None,
        indexed_at: Utc::now(),
        edited_at: edited.then(Utc::now),
        record,
        seiran_counterpart_author: None,
        threadgate_allow: None,
    };
    let ingest = |post: BskyPost| {
        let (pool, queue, http) = (pool.clone(), queue.clone(), http.clone());
        async move {
            upsert_bsky_post_deferring_gates(&pool, &queue, &http, author, &post)
                .await
                .unwrap()
        }
    };
    let stored = |id: i64| {
        let pool = pool.clone();
        async move {
            sqlx::query_as::<_, (String, String, bool)>(
                "SELECT body, at_cid, edited_at IS NOT NULL FROM posts WHERE id = $1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };

    let id = ingest(view("a", "cid1", plain("編集前"), false)).await;
    let again = ingest(view("a", "cid2", plain("編集後"), true)).await;
    assert_eq!(id, again);
    assert_eq!(
        stored(id).await,
        ("編集後".to_string(), "cid2".to_string(), true)
    );
    assert_eq!(past_versions(&pool, id).await.unwrap()[0].body, "編集前");

    // 初めて取り込んだ時点で編集済み。
    let late = ingest(view("b", "cid2", plain("編集後"), true)).await;
    assert_eq!(
        stored(late).await,
        ("編集後".to_string(), "cid2".to_string(), true)
    );

    // 他 seiran の投稿の `text` は Bluesky 向けの本文なので使わない。CID だけ進める。
    let sp = ingest(view("c", "cid1", seiran("Bsky向け", None), false)).await;
    ingest(view("c", "cid2", seiran("Bsky向け2", None), true)).await;
    let before_edit = ("編集前".to_string(), "cid2".to_string(), false);
    assert_eq!(stored(sp).await, before_edit);
    let sp_uri = format!("at://{did}/app.bsky.feed.post/c{suffix}");
    let origin = seiran_origin_by_at_uri(&pool, &sp_uri).await.unwrap();
    assert!(origin.is_none(), "ローカルのアクターの投稿は取りに行かない");
    sqlx::query("UPDATE actors SET actor_type = 'bsky' WHERE id = $1")
        .bind(author)
        .execute(&pool)
        .await
        .unwrap();
    let origin = seiran_origin_by_at_uri(&pool, &sp_uri).await.unwrap();
    assert_eq!(
        origin.map(|o| (o.post_id, o.ap_uri)),
        Some((sp, format!("https://example.invalid/notes/{suffix}")))
    );
}

/// 元サーバーの Note で編集を反映すると、本文と過去の版が揃い、他の内容は変わらない。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn seiran_edit_replaces_body_and_history_only() {
    let pool = test_db_pool().await;
    let author = create_fixture_local_actor(&pool, "editseiran").await;
    let post_id = create_fixture_post(
        &pool,
        author,
        FixturePost {
            body: "メンションが Bsky 表記の本文",
            ..Default::default()
        },
    )
    .await;
    let facets = serde_json::json!([{"byteStart": 0, "byteEnd": 1, "did": "did:plc:x"}]);
    sqlx::query("UPDATE posts SET content_warning = '注意', mention_facets = $2 WHERE id = $1")
        .bind(post_id)
        .bind(&facets)
        .execute(&pool)
        .await
        .unwrap();
    let emoji = serde_json::json!({":a:": "https://example.invalid/a.png"});
    let version = |body: &str| SeiranPostVersion {
        body: body.to_string(),
        written_at: Utc::now(),
    };
    let apply = |body: &'static str, at: DateTime<Utc>, history: Vec<SeiranPostVersion>| {
        let (pool, emoji) = (pool.clone(), emoji.clone());
        async move {
            apply_post_edit(
                &pool,
                post_id,
                &PostEdit {
                    edited_at: at,
                    text: EditedText {
                        body,
                        content_html: None,
                        emoji_map: &emoji,
                        mention_facets: None,
                    },
                    scope: EditScope::Seiran { history: &history },
                },
            )
            .await
            .unwrap()
        }
    };
    let bodies = || async {
        past_versions(&pool, post_id)
            .await
            .unwrap()
            .into_iter()
            .map(|v| v.body)
            .collect::<Vec<_>>()
    };

    let at =
        DateTime::from_timestamp_micros((Utc::now() + Duration::seconds(10)).timestamp_micros())
            .unwrap();
    assert_eq!(
        apply("編集後 :a:", at, vec![version("編集前 :a:")]).await,
        PostEditOutcome::Applied { body_changed: true }
    );
    assert_eq!(bodies().await, vec!["編集前 :a:"]);
    // もう一方のプロトコルから同じ編集が届いても増えない。
    assert_eq!(
        apply("編集後 :a:", at, vec![version("編集前 :a:")]).await,
        PostEditOutcome::Ignored
    );
    assert_eq!(bodies().await, vec!["編集前 :a:"]);

    let row: (String, Option<String>, serde_json::Value) =
        sqlx::query_as("SELECT body, content_warning, mention_facets FROM posts WHERE id = $1")
            .bind(post_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(row, ("編集後 :a:".into(), Some("注意".into()), facets));
    let first = &past_versions(&pool, post_id).await.unwrap()[0];
    assert_eq!(first.emoji_map.as_ref(), Some(&emoji));
    assert_eq!(first.content_warning.as_deref(), Some("注意"));

    // 初めて取り込んだ時点で編集済みだった投稿（本文は最新、過去の版は無い）。
    sqlx::query("DELETE FROM post_versions WHERE post_id = $1")
        .bind(post_id)
        .execute(&pool)
        .await
        .unwrap();
    apply("編集後 :a:", at, vec![version("編集前 :a:")]).await;
    assert_eq!(bodies().await, vec!["編集前 :a:"]);
}

async fn request(
    app: &axum::Router,
    token: &str,
    method: &str,
    uri: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let res = app
        .clone()
        .oneshot(authed_json_request(method, uri, token, body))
        .await
        .unwrap();
    (res.status(), body_json(res).await)
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn own_post_is_edited_once_within_five_minutes() {
    let pool = test_db_pool().await;
    let app = test_router().await;
    let username = "seiran8";
    let token = login_test_user(&app, username).await;
    let actor_id: i64 =
        sqlx::query_scalar("SELECT id FROM actors WHERE username = $1 AND actor_type = 'local'")
            .bind(username)
            .fetch_one(&pool)
            .await
            .unwrap();
    let post = |body, visibility, minutes_ago| FixturePost {
        body,
        visibility: Some(visibility),
        created_at: Some(Utc::now() - Duration::minutes(minutes_ago)),
        ..Default::default()
    };
    let edit = |id: i64, text: &'static str| {
        let (app, token) = (app.clone(), token.clone());
        async move {
            let uri = format!("/api/notes/{id}");
            let body = serde_json::json!({ "text": text });
            request(&app, &token, "PATCH", &uri, body).await
        }
    };
    let error = |code: &str| serde_json::json!(code);

    let id = create_fixture_post(&pool, actor_id, post("元の本文 #tag", "followers_only", 0)).await;
    let (status, source) = request(
        &app,
        &token,
        "GET",
        &format!("/api/notes/{id}/edit"),
        serde_json::json!({}),
    )
    .await;
    assert_eq!(
        (status, &source["text"]),
        (StatusCode::OK, &"元の本文 #tag".into())
    );

    for (text, code) in [
        ("元の本文 #tag", "EDIT_NOT_CHANGED"),
        ("元の本文 #tag #more", "EDIT_ELEMENTS_CHANGED"),
        ("元の本文", "EDIT_ELEMENTS_CHANGED"),
    ] {
        let (status, body) = edit(id, text).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
        assert_eq!(body["code"], error(code), "{text}");
    }

    let (status, body) = edit(id, "新しい本文 #tag").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["text"], "新しい本文 #tag");
    assert!(body["editedAt"].is_string());
    let versions = past_versions(&pool, id).await.unwrap();
    assert_eq!(versions.len(), 1);
    assert_eq!(versions[0].body, "元の本文 #tag");

    let (status, body) = edit(id, "もう一度 #tag").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], error("ALREADY_EDITED"));

    let old = create_fixture_post(&pool, actor_id, post("古い", "public", 6)).await;
    let (status, body) = edit(old, "変更").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["code"], error("EDIT_WINDOW_CLOSED"));

    let other = create_fixture_local_actor(&pool, "editother").await;
    let others = create_fixture_post(&pool, other, post("他人", "public", 0)).await;
    assert_eq!(edit(others, "変更").await.0, StatusCode::FORBIDDEN);
}

/// ATP の鍵と DID を持たせたテストユーザーの、画面用トークンと ATP クライアント用トークン。
async fn atp_user(
    pool: &sqlx::PgPool,
    app: &axum::Router,
    username: &str,
) -> (String, String, String) {
    // requestCrawl を本物のリレーへ送らない（接続拒否で即座に失敗する宛先）。
    std::env::set_var("ATP_RELAY_URL", "http://127.0.0.1:9");
    let token = login_test_user(app, username).await;
    let did = format!("did:plc:own{}", unique_suffix());
    let (_, pem) = seiran_common::atp::plc::generate_new_signing_key().unwrap();
    // 前回の実行で作った投稿は別の DID のものなので、リポジトリの先頭ごと作り直す。
    sqlx::query(
        "WITH a AS (
             UPDATE actors SET at_did = $1, at_signing_key_pem = $2, at_repo_cid = NULL,
                    at_repo_rev = NULL, at_repo_data_cid = NULL
             WHERE username = $3 AND actor_type = 'local' RETURNING id)
         UPDATE posts SET deleted_at = now() WHERE EXISTS (SELECT 1 FROM a WHERE a.id = actor_id)",
    )
    .bind(&did)
    .bind(&pem)
    .bind(username)
    .execute(pool)
    .await
    .unwrap();
    let res = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/xrpc/com.atproto.server.createSession")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    serde_json::json!({"identifier": did, "password": "seiranda"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let atp_token = body_json(res).await["accessJwt"]
        .as_str()
        .unwrap()
        .to_string();
    (did, token, atp_token)
}

/// 投稿の現在のレコード（`rkey`, 内容）。
async fn bsky_record(pool: &sqlx::PgPool, post_id: i64) -> (String, serde_json::Value) {
    let (rkey, bytes): (String, Vec<u8>) = sqlx::query_as(
        "SELECT p.at_rkey, b.bytes FROM posts p
         JOIN atp_blocks b ON b.cid = p.at_cid AND b.actor_id = p.actor_id WHERE p.id = $1",
    )
    .bind(post_id)
    .fetch_one(pool)
    .await
    .unwrap();
    (
        rkey,
        seiran_common::atp::decode_dagcbor_to_json(&bytes).unwrap(),
    )
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn own_edit_updates_only_the_text_of_the_bsky_record() {
    let pool = test_db_pool().await;
    let app = test_router().await;
    let (did, token, atp_token) = atp_user(&pool, &app, "seiran9").await;
    let create = |body: serde_json::Value| {
        let (app, token) = (app.clone(), token.clone());
        async move {
            let (status, note) = request(&app, &token, "POST", "/api/notes/create", body).await;
            assert_eq!(status, StatusCode::OK, "{note}");
            note["id"].as_str().unwrap().parse::<i64>().unwrap()
        }
    };
    let edit = |id: i64, text: &'static str| {
        let (app, token) = (app.clone(), token.clone());
        async move {
            let uri = format!("/api/notes/{id}");
            let body = serde_json::json!({ "text": text });
            request(&app, &token, "PATCH", &uri, body).await
        }
    };

    let id = create(serde_json::json!({"text": "元 #tag", "deliver_to_fedi": false})).await;
    let (_, before) = bsky_record(&pool, id).await;
    let (status, body) = edit(id, "編集後 #tag です").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (_, after) = bsky_record(&pool, id).await;
    let mut expected = before.clone();
    expected["text"] = "編集後 #tag です".into();
    expected["facets"][0]["index"] = serde_json::json!({"byteStart": 10, "byteEnd": 14});
    assert_eq!(after, expected, "本文と facet の位置だけが変わる");
    let action: String = sqlx::query_scalar(
        "SELECT ops_json->0->>'action' FROM atp_repo_events WHERE did = $1 ORDER BY id DESC LIMIT 1",
    )
    .bind(&did)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(action, "update");

    // Note は編集した日時と、編集前の本文を持つ。
    let res = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(format!("/notes/{id}"))
                .header("accept", "application/activity+json")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let note = body_json(res).await;
    assert!(note["updated"].is_string(), "{note}");
    assert_eq!(note["seiranPost"]["body"], "編集後 #tag です");
    assert_eq!(note["seiranPost"]["history"][0]["body"], "元 #tag");

    // CW 付きは警告文だけが Bluesky に流れるので、不可視文字を足して編集を知らせる。
    let cw = create(serde_json::json!({
        "text": "元", "content_warning": "注意", "deliver_to_fedi": false,
    }))
    .await;
    let (status, body) = edit(cw, "編集後").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(bsky_record(&pool, cw).await.1["text"], "注意\u{200B}");

    // 外部の ATP クライアントからの編集も同じ条件で受け付ける。
    let external = create(serde_json::json!({"text": "外部", "deliver_to_fedi": false})).await;
    let (rkey, record) = bsky_record(&pool, external).await;
    let put = |record: serde_json::Value| {
        let (app, token) = (app.clone(), atp_token.clone());
        let body = serde_json::json!({
            "repo": did, "collection": "app.bsky.feed.post", "rkey": rkey, "record": record,
        });
        async move {
            request(
                &app,
                &token,
                "POST",
                "/xrpc/com.atproto.repo.putRecord",
                body,
            )
            .await
        }
    };
    let mut moved = record.clone();
    moved["createdAt"] = "2026-01-01T00:00:00.000Z".into();
    moved["text"] = "編集後".into();
    assert_eq!(
        put(moved).await.0,
        StatusCode::BAD_REQUEST,
        "本文以外の変更"
    );
    let mut edited = record.clone();
    edited["text"] = "外部から編集".into();
    let (status, body) = put(edited.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(bsky_record(&pool, external).await.1, edited);
    let stored: String = sqlx::query_scalar("SELECT body FROM posts WHERE id = $1")
        .bind(external)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(stored, "外部から編集");
    assert_eq!(put(edited).await.0, StatusCode::CONFLICT, "2回目の編集");
}
