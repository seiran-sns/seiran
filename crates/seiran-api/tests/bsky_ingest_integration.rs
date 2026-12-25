//! Bsky 投稿の取り込み（`seiran_common::atp::ingest`）の結合テスト。実DBで次を固定する。
//!
//! - 拒否サーバー（`docs/architecture.md`「拒否サーバー」）の制限は、向こうから届いたもの
//!   （Jetstream、`IngestMode::Received`）にだけ掛け、こちらから取りに行くもの（AppView、
//!   `IngestMode::Fetched`）には掛けない。向こうから届いたものでも、返信・引用・メンション
//!   先のローカルユーザー本人がフォローしていれば受け取る。
//! - AppView から取得した投稿も、Jetstream と同じく `seiranPost`（本文・CW・リンクカード）を使う。
//!
//! ```sh
//! POSTGRES_USER=seiran_e2e POSTGRES_PASSWORD=seiran_e2e POSTGRES_DB=seiran_e2e DB_PORT=5433 \
//!   cargo test -p seiran-api --test bsky_ingest_integration -- --ignored
//! ```

mod support;

use seiran_common::atp::ingest::{
    parse_post_record, prepare_bsky_post, BskyPostAuthor, IngestMode,
};
use seiran_common::atp::{upsert_bsky_post_deferring_gates, BskyPost};
use support::{
    create_fixture_local_actor, create_fixture_post, test_db_pool, unique_suffix, FixturePost,
};

/// 拒否サーバーに属する Bsky アクター（PDS ホストは確認済みにして、DID 解決の通信を起こさない）。
async fn insert_bsky_actor(pool: &sqlx::PgPool, pds_host: &str) -> (i64, String) {
    let id = seiran_common::generate_snowflake_id(chrono::Utc::now());
    let did = format!("did:plc:ingest{}", unique_suffix());
    sqlx::query(
        "INSERT INTO actors (id, actor_type, username, domain, at_did, pds_host, pds_host_checked_at, created_at, updated_at)
         VALUES ($1, 'bsky', $2, '', $3, $4, NOW(), NOW(), NOW())",
    )
    .bind(id)
    .bind(format!("ingest{}.bsky.invalid", unique_suffix()))
    .bind(&did)
    .bind(pds_host)
    .execute(pool)
    .await
    .expect("Bsky アクター作成に失敗");
    (id, did)
}

fn reply_record(parent_at_uri: &str, text: &str) -> serde_json::Value {
    serde_json::json!({
        "$type": "app.bsky.feed.post",
        "text": text,
        "createdAt": chrono::Utc::now().to_rfc3339(),
        "reply": {
            "root": { "uri": parent_at_uri, "cid": "bafyroot" },
            "parent": { "uri": parent_at_uri, "cid": "bafyparent" },
        },
    })
}

async fn prepare(
    pool: &sqlx::PgPool,
    actor_id: i64,
    did: &str,
    record: &serde_json::Value,
    mode: IngestMode,
) -> bool {
    let at_uri = format!("at://{did}/app.bsky.feed.post/{}", unique_suffix());
    let parsed = parse_post_record(did, record, "bafycid".to_string()).expect("レコードの解析");
    let author = BskyPostAuthor {
        actor_id,
        username: "ingest".to_string(),
        display_name: None,
        avatar_url: None,
    };
    prepare_bsky_post(pool, did, &at_uri, parsed, author, mode)
        .await
        .is_some()
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn denied_server_restriction_applies_only_to_received_posts() {
    let pool = test_db_pool().await;
    let suffix = unique_suffix();
    let denied_host = format!("denied-{suffix}.invalid");
    sqlx::query("INSERT INTO denied_hosts (host) VALUES ($1)")
        .bind(&denied_host)
        .execute(&pool)
        .await
        .unwrap();
    seiran_common::denied_host::invalidate_cache();

    let local_actor = create_fixture_local_actor(&pool, "ingestlocal").await;
    let local_post = create_fixture_post(
        &pool,
        local_actor,
        FixturePost {
            body: "返信先",
            ..Default::default()
        },
    )
    .await;
    let local_post_at_uri =
        format!("at://did:plc:localingest{suffix}/app.bsky.feed.post/{local_post}");
    sqlx::query("UPDATE posts SET at_uri = $1 WHERE id = $2")
        .bind(&local_post_at_uri)
        .bind(local_post)
        .execute(&pool)
        .await
        .unwrap();

    let (remote_id, remote_did) = insert_bsky_actor(&pool, &format!("pds.{denied_host}")).await;
    let record = reply_record(&local_post_at_uri, "拒否サーバーからの返信");

    // 向こうから届いた働きかけ: 返信先の本人がフォローしていなければ捨てる。
    assert!(
        !prepare(&pool, remote_id, &remote_did, &record, IngestMode::Received).await,
        "拒否サーバーからの返信は、フォローしていない相手には届かない"
    );
    // こちらから取りに行ったもの（「開く」・検索・ピン留め等）は制限しない。
    assert!(
        prepare(&pool, remote_id, &remote_did, &record, IngestMode::Fetched).await,
        "取得した投稿には拒否サーバーの制限を掛けない"
    );
    // 返信先の本人がフォローしていれば、向こうから届いたものも受け取る。
    sqlx::query(
        "INSERT INTO follows (follower_actor_id, target_actor_id, status) VALUES ($1, $2, 'accepted')",
    )
    .bind(local_actor)
    .bind(remote_id)
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        prepare(&pool, remote_id, &remote_did, &record, IngestMode::Received).await,
        "フォローされていれば、拒否サーバーからの返信も届く"
    );

    sqlx::query("DELETE FROM denied_hosts WHERE host = $1")
        .bind(&denied_host)
        .execute(&pool)
        .await
        .unwrap();
    seiran_common::denied_host::invalidate_cache();
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn appview_fetched_post_uses_seiran_post() {
    let pool = test_db_pool().await;
    let queue = seiran_common::Messaging::local().job_queue;
    let http = reqwest::Client::new();
    let (actor_id, did) = insert_bsky_actor(&pool, "pds.example.invalid").await;

    let suffix = unique_suffix();
    let card_url = format!("https://example.com/ingest-{suffix}");
    // Bsky 側の `text` は改行もリンクカードも持たない（標準フィールドだけから作った場合の姿）。
    let record = serde_json::json!({
        "$type": "app.bsky.feed.post",
        "text": "1行目 2行目",
        "createdAt": chrono::Utc::now().to_rfc3339(),
        "seiranPost": {
            "body": "1行目\n2行目",
            "emojiMap": {},
            "linkCards": [{ "url": card_url, "title": "カード", "description": "説明" }],
            "visibility": "public",
            "attachments": [],
            "contentWarning": "注意書き",
            "counterpartAuthorId": format!("https://example.com/users/ingest{suffix}"),
        },
    });
    let post = BskyPost {
        uri: format!("at://{did}/app.bsky.feed.post/{suffix}"),
        cid: "bafycid".to_string(),
        author_did: did.clone(),
        author_handle: "ingest.bsky.invalid".to_string(),
        author_display_name: None,
        author_avatar: None,
        indexed_at: chrono::Utc::now(),
        edited_at: None,
        record,
        seiran_counterpart_author: None,
        threadgate_allow: None,
    };

    let post_id = upsert_bsky_post_deferring_gates(&pool, &queue, &http, actor_id, &post)
        .await
        .expect("AppView 投稿の保存");

    let (body, cw): (String, Option<String>) =
        sqlx::query_as("SELECT body, content_warning FROM posts WHERE id = $1")
            .bind(post_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(body, "1行目\n2行目", "seiranPost の本文を使う");
    assert_eq!(cw.as_deref(), Some("注意書き"), "seiranPost の CW を使う");
    let cards: Vec<String> =
        sqlx::query_scalar("SELECT url FROM post_link_cards WHERE post_id = $1")
            .bind(post_id)
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(cards, vec![card_url], "seiranPost のリンクカードを使う");

    // 同じ投稿をもう一度取り込んでも重複せず、同じ id を返す。
    let again = upsert_bsky_post_deferring_gates(&pool, &queue, &http, actor_id, &post)
        .await
        .unwrap();
    assert_eq!(again, post_id);
}
