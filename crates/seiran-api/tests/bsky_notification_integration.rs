//! AppView の通知一覧で見つけた働きかけの処理（`Job::BskyNotificationProcess`）と、その
//! ポーリングの進み具合の結合テスト。実DBで次を固定する。
//!
//! - ローカルの誰もフォローしていない相手からの返信・いいね・リポストを保存して通知する。
//! - 同じものを何度処理しても、先に別の経路で保存されていても、通知はちょうど1件になる。
//! - `silent`（DID 転入前の反応）は保存だけして通知しない。
//!
//! ```sh
//! POSTGRES_USER=seiran_e2e POSTGRES_PASSWORD=seiran_e2e POSTGRES_DB=seiran_e2e DB_PORT=5433 \
//!   cargo test -p seiran-api --test bsky_notification_integration -- --ignored
//! ```

mod support;

use std::sync::Arc;

use seiran_common::atp::inbound::InboundDeps;
use seiran_common::atp::{upsert_bsky_post_deferring_gates, BskyPost};
use seiran_common::jobs::bsky_notification_process::{process, Notified};
use seiran_common::queue::InMemoryJobQueue;
use seiran_common::repository::bsky_notification_poll as poll_repo;
use seiran_common::streaming::StreamHub;
use seiran_common::traits::JobQueue;
use support::{
    create_fixture_local_actor, create_fixture_post, test_db_pool, unique_suffix, FixturePost,
};

struct Fixture {
    pool: sqlx::PgPool,
    queue: Arc<dyn JobQueue>,
    http: reqwest::Client,
    hub: StreamHub,
    local_actor: i64,
    local_post: i64,
    local_post_uri: String,
    remote_actor: i64,
    remote_did: String,
}

impl Fixture {
    async fn new() -> Self {
        // 返信許可の取得などで外へ出ないようにする（取得できなければ「制限なし」になる）。
        std::env::set_var("ATP_APPVIEW_URL", "http://127.0.0.1:9");
        let pool = test_db_pool().await;
        let suffix = unique_suffix();
        let local_actor = create_fixture_local_actor(&pool, "notified").await;
        let local_post = create_fixture_post(
            &pool,
            local_actor,
            FixturePost {
                body: "反応の対象",
                ..Default::default()
            },
        )
        .await;
        let local_post_uri = format!("at://did:plc:local{suffix}/app.bsky.feed.post/{local_post}");
        sqlx::query("UPDATE posts SET at_uri = $1 WHERE id = $2")
            .bind(&local_post_uri)
            .bind(local_post)
            .execute(&pool)
            .await
            .unwrap();
        let remote_actor = seiran_common::generate_snowflake_id(chrono::Utc::now());
        let remote_did = format!("did:plc:stranger{suffix}");
        sqlx::query(
            "INSERT INTO actors (id, actor_type, username, domain, at_did, pds_host, pds_host_checked_at, created_at, updated_at)
             VALUES ($1, 'bsky', $2, '', $3, 'pds.invalid', NOW(), NOW(), NOW())",
        )
        .bind(remote_actor)
        .bind(format!("stranger{suffix}.bsky.invalid"))
        .bind(&remote_did)
        .execute(&pool)
        .await
        .unwrap();
        Self {
            pool,
            queue: Arc::new(InMemoryJobQueue::new()),
            http: reqwest::Client::new(),
            hub: StreamHub::new(),
            local_actor,
            local_post,
            local_post_uri,
            remote_actor,
            remote_did,
        }
    }

    fn uri(&self, collection: &str) -> String {
        format!("at://{}/{collection}/{}", self.remote_did, unique_suffix())
    }

    fn reply_record(&self) -> serde_json::Value {
        let parent = serde_json::json!({ "uri": self.local_post_uri, "cid": "bafyparent" });
        serde_json::json!({
            "$type": "app.bsky.feed.post",
            "text": "知らない人からの返信",
            "createdAt": chrono::Utc::now().to_rfc3339(),
            "reply": { "root": parent, "parent": parent },
        })
    }

    fn subject_record(&self) -> serde_json::Value {
        serde_json::json!({
            "createdAt": chrono::Utc::now().to_rfc3339(),
            "subject": { "uri": self.local_post_uri, "cid": "bafysubject" },
        })
    }

    async fn process(&self, at_uri: &str, record: &serde_json::Value, silent: bool) {
        process(
            InboundDeps {
                pool: &self.pool,
                job_queue: &self.queue,
                http: &self.http,
                stream_hub: &self.hub,
            },
            &Notified {
                author_did: self.remote_did.clone(),
                at_uri: at_uri.to_string(),
                cid: "bafyrecord".to_string(),
                record: record.clone(),
                silent,
            },
        )
        .await
        .expect("通知の処理に失敗");
    }

    async fn notifications(&self, kind: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM notifications
             WHERE recipient_actor_id = $1 AND notifier_actor_id = $2 AND type = $3",
        )
        .bind(self.local_actor)
        .bind(self.remote_actor)
        .bind(kind)
        .fetch_one(&self.pool)
        .await
        .unwrap()
    }

    async fn reactions(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM reactions WHERE post_id = $1 AND actor_id = $2")
            .bind(self.local_post)
            .bind(self.remote_actor)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn reply_from_unfollowed_actor_is_saved_and_notified_once() {
    let f = Fixture::new().await;
    let uri = f.uri("app.bsky.feed.post");
    let record = f.reply_record();
    f.process(&uri, &record, false).await;
    f.process(&uri, &record, false).await;

    let parent: Option<i64> =
        sqlx::query_scalar("SELECT reply_to_post_id FROM posts WHERE at_uri = $1")
            .bind(&uri)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(parent, Some(f.local_post));
    assert_eq!(f.notifications("reply").await, 1);
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn reply_already_saved_by_another_route_is_still_notified() {
    let f = Fixture::new().await;
    let uri = f.uri("app.bsky.feed.post");
    let record = f.reply_record();
    let post = BskyPost {
        uri: uri.clone(),
        cid: "bafyrecord".to_string(),
        author_did: f.remote_did.clone(),
        author_handle: "stranger.bsky.invalid".to_string(),
        author_display_name: None,
        author_avatar: None,
        indexed_at: chrono::Utc::now(),
        edited_at: None,
        record: record.clone(),
        seiran_counterpart_author: None,
        threadgate_allow: None,
    };
    let post_id =
        upsert_bsky_post_deferring_gates(&f.pool, &f.queue, &f.http, f.remote_actor, &post)
            .await
            .unwrap();
    assert_eq!(f.notifications("reply").await, 0);
    f.process(&uri, &record, false).await;
    assert_eq!(f.notifications("reply").await, 1);

    // こちらで削除した投稿は、通知一覧に残っていても通知しない。
    sqlx::query("DELETE FROM notifications WHERE note_id = $1")
        .bind(post_id)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE posts SET deleted_at = NOW() WHERE id = $1")
        .bind(post_id)
        .execute(&f.pool)
        .await
        .unwrap();
    f.process(&uri, &record, false).await;
    assert_eq!(f.notifications("reply").await, 0);
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn like_and_repost_from_unfollowed_actor_are_notified_once() {
    let f = Fixture::new().await;
    let like = f.uri("app.bsky.feed.like");
    let repost = f.uri("app.bsky.feed.repost");
    let record = f.subject_record();
    for _ in 0..2 {
        f.process(&like, &record, false).await;
        f.process(&repost, &record, false).await;
    }
    assert_eq!(f.reactions().await, 1);
    assert_eq!(f.notifications("reaction").await, 1);
    let reposts: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM posts WHERE repost_of_post_id = $1")
            .bind(f.local_post)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert_eq!(reposts, 1);
    assert_eq!(f.notifications("repost").await, 1);
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn silent_records_are_saved_without_notification() {
    let f = Fixture::new().await;
    let reply = f.uri("app.bsky.feed.post");
    f.process(&f.uri("app.bsky.feed.like"), &f.subject_record(), true)
        .await;
    f.process(&f.uri("app.bsky.feed.repost"), &f.subject_record(), true)
        .await;
    f.process(&reply, &f.reply_record(), true).await;

    assert_eq!(f.reactions().await, 1);
    let saved: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM posts WHERE at_uri = $1)")
        .bind(&reply)
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert!(saved);
    for kind in ["reaction", "repost", "reply"] {
        assert_eq!(f.notifications(kind).await, 0, "{kind}");
    }
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn poll_progress_never_goes_back_and_remembers_queued_uris() {
    let f = Fixture::new().await;
    sqlx::query("UPDATE actors SET at_did = $1, at_signing_key_pem = 'pem' WHERE id = $2")
        .bind(format!("did:plc:poll{}", unique_suffix()))
        .bind(f.local_actor)
        .execute(&f.pool)
        .await
        .unwrap();
    let account = || async {
        poll_repo::accounts(&f.pool)
            .await
            .unwrap()
            .into_iter()
            .find(|a| a.actor_id == f.local_actor)
    };
    assert_eq!(account().await.unwrap().last_indexed_at, None);

    let newest = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    for at in [newest, newest - chrono::Duration::hours(1)] {
        poll_repo::advance(&f.pool, f.local_actor, at)
            .await
            .unwrap();
    }
    assert_eq!(account().await.unwrap().last_indexed_at, Some(newest));

    let uris = ["at://a".to_string(), "at://b".to_string()];
    poll_repo::mark_seen(&f.pool, f.local_actor, &uris[..1])
        .await
        .unwrap();
    assert_eq!(
        poll_repo::unseen(&f.pool, f.local_actor, &uris)
            .await
            .unwrap(),
        vec!["at://b".to_string()]
    );

    // DID 転入の投稿を取り込み終えるまでは対象にしない（反応の対象の投稿がまだ無い）。
    sqlx::query("UPDATE actors SET atp_activation_pending = TRUE WHERE id = $1")
        .bind(f.local_actor)
        .execute(&f.pool)
        .await
        .unwrap();
    assert!(account().await.is_none());
}
