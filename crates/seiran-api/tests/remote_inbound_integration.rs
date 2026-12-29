//! リモートから届いた投稿・リポスト・リアクションの保存後の処理（`seiran_common::remote_inbound`）
//! の結合テスト。AP と ATP の受信が共通に通る規則を実DBで固定する。
//!
//! - 返信・引用・メンションの通知は、ローカルユーザーの投稿・ローカルユーザーにだけ送り、
//!   投稿者自身を除き、返信先の本人へのメンションは返信の通知と重ねない。
//! - 通知を作らなかった（ミュート等）宛先には、ストリーミングのイベントも送らない。
//! - リポスト・リアクションの通知は対象の投稿者へ送り、自分の投稿へのものは送らない。
//!
//! ```sh
//! POSTGRES_USER=seiran_e2e POSTGRES_PASSWORD=seiran_e2e POSTGRES_DB=seiran_e2e DB_PORT=5433 \
//!   cargo test -p seiran-api --test remote_inbound_integration -- --ignored
//! ```

mod support;

use seiran_common::remote_inbound::{
    on_post_received, on_repost_received, save_received_reaction, ReceivedPost, ReceivedReaction,
    ReceivedRepost, RemoteActor,
};
use seiran_common::StreamHub;
use support::{
    create_fixture_local_actor, create_fixture_post, test_db_pool, unique_suffix, FixturePost,
};

/// Fedi のリモートアクター。
async fn insert_fedi_actor(pool: &sqlx::PgPool) -> i64 {
    let id = seiran_common::generate_snowflake_id(chrono::Utc::now());
    let suffix = unique_suffix();
    sqlx::query(
        "INSERT INTO actors (id, actor_type, username, domain, ap_uri, created_at, updated_at)
         VALUES ($1, 'fedi', $2, 'remote.invalid', $3, NOW(), NOW())",
    )
    .bind(id)
    .bind(format!("remote{suffix}"))
    .bind(format!("https://remote.invalid/users/remote{suffix}"))
    .execute(pool)
    .await
    .expect("リモートアクター作成に失敗");
    id
}

fn remote_actor(actor_id: i64) -> RemoteActor<'static> {
    RemoteActor {
        actor_id,
        actor_type: "fedi",
        username: "remote",
        domain: Some("remote.invalid"),
        display_name: None,
        avatar_url: None,
    }
}

/// `note_id` に紐づく通知の (宛先, 種別)。
async fn notifications_for(pool: &sqlx::PgPool, note_id: i64) -> Vec<(i64, String)> {
    sqlx::query_as(
        "SELECT recipient_actor_id, type::text FROM notifications WHERE note_id = $1
         ORDER BY recipient_actor_id, type::text",
    )
    .bind(note_id)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// ハブに溜まったイベントの (宛先, 種別)。
fn drain_events(
    rx: &mut tokio::sync::broadcast::Receiver<seiran_common::StreamEvent>,
) -> Vec<(i64, String)> {
    let mut events = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        let payload: serde_json::Value = serde_json::from_str(&ev.payload).unwrap_or_default();
        let kind = payload["type"].as_str().unwrap_or_default().to_string();
        for recipient in ev.recipients.iter() {
            events.push((*recipient, kind.clone()));
        }
    }
    events.sort();
    events
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn post_notifications_follow_shared_rules() {
    let pool = test_db_pool().await;
    let hub = StreamHub::new();
    let mut rx = hub.subscribe();

    let replied = create_fixture_local_actor(&pool, "inboundreplied").await;
    let quoted = create_fixture_local_actor(&pool, "inboundquoted").await;
    let mentioned = create_fixture_local_actor(&pool, "inboundmentioned").await;
    let muting = create_fixture_local_actor(&pool, "inboundmuting").await;
    let author = insert_fedi_actor(&pool).await;
    sqlx::query("INSERT INTO mutes (muter_actor_id, muted_actor_id) VALUES ($1, $2)")
        .bind(muting)
        .bind(author)
        .execute(&pool)
        .await
        .unwrap();

    let parent = create_fixture_post(
        &pool,
        replied,
        FixturePost {
            body: "返信先",
            ..Default::default()
        },
    )
    .await;
    let quote_target = create_fixture_post(
        &pool,
        quoted,
        FixturePost {
            body: "引用元",
            ..Default::default()
        },
    )
    .await;
    let post_id = create_fixture_post(
        &pool,
        author,
        FixturePost {
            body: "リモートの返信",
            reply_to_post_id: Some(parent),
            ..Default::default()
        },
    )
    .await;

    let source_uri = format!("https://remote.invalid/notes/{}", unique_suffix());
    on_post_received(
        &pool,
        &hub,
        &ReceivedPost {
            post_id,
            author: remote_actor(author),
            source_uri: &source_uri,
            body: "リモートの返信",
            created_at: chrono::Utc::now(),
            visibility: "public",
            reply_to_post_id: Some(parent),
            quote_of_post_id: Some(quote_target),
            // 返信先の本人・投稿者自身・重複はメンションの通知にしない。
            mentioned_local_actor_ids: &[replied, author, quoted, mentioned, mentioned, muting],
            recipient_actor_ids: &[],
            attachments: &[],
            emojis: &serde_json::json!({}),
        },
    )
    .await;

    let mut expected = vec![
        (replied, "reply".to_string()),
        (quoted, "quote".to_string()),
        (quoted, "mention".to_string()),
        (mentioned, "mention".to_string()),
    ];
    expected.sort();
    assert_eq!(notifications_for(&pool, post_id).await, expected);
    // ミュートしている人には通知を作らず、イベントも送らない。
    let events: Vec<_> = drain_events(&mut rx)
        .into_iter()
        .filter(|(_, kind)| kind != "note")
        .collect();
    assert_eq!(events, expected);
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn repost_and_reaction_notify_the_local_author() {
    let pool = test_db_pool().await;
    let hub = StreamHub::new();

    let local = create_fixture_local_actor(&pool, "inboundlocal").await;
    let remote = insert_fedi_actor(&pool).await;
    let target = create_fixture_post(
        &pool,
        local,
        FixturePost {
            body: "対象",
            ..Default::default()
        },
    )
    .await;

    let repost_id = create_fixture_post(
        &pool,
        remote,
        FixturePost {
            body: "",
            ..Default::default()
        },
    )
    .await;
    on_repost_received(
        &pool,
        &hub,
        &ReceivedRepost {
            post_id: repost_id,
            reposter: remote_actor(remote),
            repost_of_post_id: Some(target),
            source_uri: &format!("https://remote.invalid/announce/{}", unique_suffix()),
        },
    )
    .await;
    assert_eq!(
        notifications_for(&pool, repost_id).await,
        vec![(local, "repost".to_string())]
    );

    let reaction = |reactor: i64, content: &'static str| ReceivedReaction {
        post_id: target,
        post_author_id: local,
        reactor: RemoteActor {
            actor_id: reactor,
            ..remote_actor(reactor)
        },
        reaction_type: "emoji",
        content,
        emoji_url: None,
        ap_activity_id: None,
        at_uri: None,
        dedupe_reaction_id: None,
    };
    save_received_reaction(&pool, &hub, &reaction(remote, "\u{2764}\u{fe0f}"))
        .await
        .unwrap();
    // 異体字セレクタは保存時に除く。自分の投稿へのリアクションは保存するが通知しない。
    save_received_reaction(&pool, &hub, &reaction(local, "🎉"))
        .await
        .unwrap();

    assert_eq!(
        notifications_for(&pool, target).await,
        vec![(local, "reaction".to_string())]
    );
    let reacted: Vec<(i64, String)> = sqlx::query_as(
        "SELECT actor_id, content FROM reactions WHERE post_id = $1 ORDER BY actor_id",
    )
    .bind(target)
    .fetch_all(&pool)
    .await
    .unwrap();
    let mut expected = vec![(remote, "\u{2764}".to_string()), (local, "🎉".to_string())];
    expected.sort();
    assert_eq!(reacted, expected);
}
