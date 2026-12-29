//! リポジトリ層の結合テスト。単体テストでは検出できない「SQL の実行時エラー（列の書き漏れ・
//! 型の不一致）」と「同時実行時の整合性（レースコンディション）」を実DBで固定する。
//!
//! 各テストは一意なユーザー名・IDの fixture を作るため、並列実行しても互いに干渉しない。
//! 接続先DB・実行手順は `tests/support/mod.rs` のモジュールdoc参照（結合テスト専用DB必須。
//! マイグレーションはハーネスが適用する）。
//!
//! ```sh
//! POSTGRES_USER=seiran_e2e POSTGRES_PASSWORD=seiran_e2e POSTGRES_DB=seiran_e2e DB_PORT=5433 \
//!   cargo test -p seiran-api --test repository_integration -- --ignored
//! ```

mod support;

use seiran_common::repository::{
    AuthRateLimitRepository, CategoryRename, DmRepository, EmojiEdit, EmojiRepository,
    FollowRepository, HashtagRepository, ListRepository, NewReaction, Page,
    PgAuthRateLimitRepository, PgDmRepository, PgEmojiRepository, PgFollowRepository,
    PgHashtagRepository, PgListRepository, PgPinnedPostsRepository, PgPostRepository,
    PgReactionRepository, PgRemoteEmojiRepository, PinnedPostsRepository, PostRepository,
    ReactionRepository, ReferencingKinds, RemoteEmojiIdPage, RemoteEmojiRepository, TimelinePost,
    MAX_PINNED_POSTS,
};
use support::{
    create_fixture_local_actor, create_fixture_post, test_db_pool, unique_suffix, FixturePost,
};

fn ids(rows: &[TimelinePost]) -> Vec<i64> {
    rows.iter().map(|p| p.id).collect()
}

/// `TimelinePost`を返す全クエリを、結果行が返る状態で実行する。列の書き漏れや型の不一致は
/// 行のデコード時にしか顕在化しないため、各クエリが少なくとも1行返すデータを用意する
/// （`timeline_post_columns!()`への集約後に列を足した際の回帰検出用）。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn every_timeline_post_query_decodes_rows() {
    let pool = test_db_pool().await;
    let posts = PgPostRepository::new(pool.clone());
    let alice = create_fixture_local_actor(&pool, "rialice").await;
    let bob = create_fixture_local_actor(&pool, "ribob").await;
    PgFollowRepository::new(pool.clone())
        .insert_accepted(bob, alice)
        .await
        .unwrap();

    let tag = format!("ritag{}", unique_suffix());
    let body = format!("最初の投稿 #{tag}");
    let first = create_fixture_post(
        &pool,
        alice,
        FixturePost {
            body: &body,
            content_warning: Some("注意"),
            ..FixturePost::default()
        },
    )
    .await;
    let reply = create_fixture_post(
        &pool,
        alice,
        FixturePost {
            body: "返信",
            reply_to_post_id: Some(first),
            ..FixturePost::default()
        },
    )
    .await;
    let dm = create_fixture_post(
        &pool,
        alice,
        FixturePost {
            body: "DM",
            visibility: Some("direct"),
            recipient_actor_ids: &[bob],
            ..FixturePost::default()
        },
    )
    .await;
    sqlx::query("UPDATE posts SET thread_root_post_id = id WHERE id = $1")
        .bind(dm)
        .execute(&pool)
        .await
        .unwrap();

    let home = posts
        .home_timeline(bob, 20, None, None, false)
        .await
        .unwrap();
    assert!(ids(&home).contains(&first), "home_timeline");
    let local = posts
        .local_timeline(Some(bob), 50, None, None, false)
        .await
        .unwrap();
    assert!(ids(&local).contains(&first), "local_timeline");
    let social = posts
        .social_timeline(bob, 50, None, None, false)
        .await
        .unwrap();
    assert!(ids(&social).contains(&first), "social_timeline");
    let global = posts
        .global_timeline(Some(bob), 50, None, None, false)
        .await
        .unwrap();
    assert!(ids(&global).contains(&first), "global_timeline");
    let by_actor = posts
        .timeline_by_actor(alice, Some(bob), 20, None, None, false)
        .await
        .unwrap();
    assert!(ids(&by_actor).contains(&first), "timeline_by_actor");
    let mentions = posts
        .mentions_timeline(bob, true, 20, None, None)
        .await
        .unwrap();
    assert!(ids(&mentions).contains(&dm), "mentions_timeline");
    let before = posts
        .context_before(alice, reply, 5, Some(bob))
        .await
        .unwrap();
    assert!(ids(&before).contains(&first), "context_before");
    let after = posts
        .context_after(alice, first, 5, Some(bob))
        .await
        .unwrap();
    assert!(ids(&after).contains(&reply), "context_after");
    let descendants = posts
        .thread_descendants(first, 20, Some(bob))
        .await
        .unwrap();
    assert!(ids(&descendants).contains(&reply), "thread_descendants");

    let page = Page {
        limit: 20,
        until_id: None,
        since_id: None,
    };
    let replies_only = ReferencingKinds {
        replies: true,
        ..ReferencingKinds::default()
    };
    let replies = posts
        .referencing_posts(first, replies_only, page, Some(bob))
        .await
        .unwrap();
    assert_eq!(ids(&replies), vec![reply], "referencing_posts");
    let older = Page {
        until_id: Some(reply),
        ..page
    };
    assert!(posts
        .referencing_posts(first, replies_only, older, Some(bob))
        .await
        .unwrap()
        .is_empty());

    let single = posts.find_by_id(first).await.unwrap().expect("find_by_id");
    assert_eq!(single.content_warning.as_deref(), Some("注意"));
    assert!(posts
        .find_by_id_including_deleted(first)
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        ids(&posts.find_by_ids(&[first]).await.unwrap()),
        vec![first]
    );
    assert!(posts
        .find_by_id_for_viewer(first, Some(bob))
        .await
        .unwrap()
        .is_some());
    assert_eq!(
        ids(
            &seiran_common::repository::find_visible_posts_by_ids(&pool, &[first], Some(bob))
                .await
                .unwrap()
        ),
        vec![first]
    );
    assert_eq!(
        ids(
            &seiran_common::repository::find_posts_by_ids_including_deleted(&pool, &[first])
                .await
                .unwrap()
        ),
        vec![first]
    );

    let pins = PgPinnedPostsRepository::new(pool.clone());
    pins.pin(alice, first).await.unwrap();
    let pinned = pins.list_timeline_by_actor(alice, Some(bob)).await.unwrap();
    assert_eq!(ids(&pinned), vec![first], "list_timeline_by_actor");

    let hashtags = PgHashtagRepository::new(pool.clone());
    hashtags.link_post(first, &body).await.unwrap();
    let tagged = hashtags
        .timeline(&tag, 20, None, None, Some(bob))
        .await
        .unwrap();
    assert_eq!(ids(&tagged), vec![first], "hashtag timeline");

    let lists = PgListRepository::new(pool.clone());
    let list_id = seiran_common::generate_snowflake_id(chrono::Utc::now());
    lists
        .create(list_id, bob, "fixture", true, chrono::Utc::now())
        .await
        .unwrap();
    lists
        .add_member(list_id, alice, chrono::Utc::now())
        .await
        .unwrap();
    let listed = lists.timeline(list_id, 20, None, None).await.unwrap();
    assert!(ids(&listed).contains(&first), "list timeline");

    let thread = PgDmRepository::new(pool.clone())
        .thread_messages(dm, bob, 20, None, None)
        .await
        .unwrap();
    assert_eq!(ids(&thread), vec![dm], "thread_messages");
}

/// リアクションの切り替えは旧値を返し、取り消しは削除した行を返す。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn reaction_upsert_returns_previous_and_delete_returns_removed_row() {
    let pool = test_db_pool().await;
    let repo = PgReactionRepository::new(pool.clone());
    let author = create_fixture_local_actor(&pool, "rrauthor").await;
    let reactor = create_fixture_local_actor(&pool, "rrreactor").await;
    let post = create_fixture_post(
        &pool,
        author,
        FixturePost {
            body: "r",
            ..Default::default()
        },
    )
    .await;

    let reaction = |content: &'static str, activity: &'static str| NewReaction {
        id: seiran_common::generate_snowflake_id(chrono::Utc::now()),
        post_id: post,
        actor_id: reactor,
        reaction_type: "emoji",
        content,
        ap_activity_id: Some(activity),
        at_uri: None,
        emoji_url: None,
    };
    let first = repo.upsert(&reaction("👍", "act-1")).await.unwrap();
    assert!(first.previous.is_none());
    let switched = repo.upsert(&reaction("🎉", "act-2")).await.unwrap();
    let previous = switched.previous.expect("切り替え時は旧値を返す");
    assert_eq!(previous.content, "👍");
    assert_eq!(previous.ap_activity_id.as_deref(), Some("act-1"));

    // 内容違いの取り消しは何も消さない。
    assert!(repo
        .delete_local(post, reactor, Some("👍"))
        .await
        .unwrap()
        .is_none());
    let removed = repo
        .delete_local(post, reactor, None)
        .await
        .unwrap()
        .expect("内容を問わない取り消しは現在の行を消す");
    assert_eq!(removed.content, "🎉");
    assert_eq!(removed.ap_activity_id.as_deref(), Some("act-2"));

    // 異体字セレクタ付きで保存された古い行も、除いた形の指定で見つかり、取り消せる。
    repo.upsert(&reaction("\u{2764}\u{fe0f}", "act-3"))
        .await
        .unwrap();
    let reactors = repo
        .actors_for_reaction(post, Some("\u{2764}"), Some(author), 10)
        .await
        .unwrap();
    assert_eq!(reactors.len(), 1);
    assert!(repo
        .delete_local(post, reactor, Some("\u{2764}"))
        .await
        .unwrap()
        .is_some());
}

/// `noteUpdated` の配信先の材料（可視性は enum 列なので文字列で読めること）が取れる。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn note_update_targets_reads_visibility_and_author_locality() {
    let pool = test_db_pool().await;
    let repo = PgReactionRepository::new(pool.clone());
    let author = create_fixture_local_actor(&pool, "nuauthor").await;
    let post = create_fixture_post(
        &pool,
        author,
        FixturePost {
            body: "nu",
            visibility: Some("followers_only"),
            ..Default::default()
        },
    )
    .await;

    let targets = repo.note_update_targets(post).await.unwrap();
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].post_id, post);
    assert_eq!(targets[0].author_id, author);
    assert_eq!(targets[0].visibility, "followers_only");
    assert!(targets[0].author_is_local);
}

/// よく使う絵文字の順位付け（メモリ上、`handlers::notes::frequent_ranking`）に渡す、自分が付けている
/// リアクションの内容と時刻が取れる。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn list_uses_by_actor_returns_own_reactions() {
    let pool = test_db_pool().await;
    let repo = PgReactionRepository::new(pool.clone());
    let author = create_fixture_local_actor(&pool, "rfauthor").await;
    let reactor = create_fixture_local_actor(&pool, "rfreactor").await;
    let other = create_fixture_local_actor(&pool, "rfother").await;

    for (i, (actor, content)) in [(reactor, "👍"), (reactor, "🎉"), (other, "😂")]
        .into_iter()
        .enumerate()
    {
        let post = create_fixture_post(
            &pool,
            author,
            FixturePost {
                body: "rf",
                ..Default::default()
            },
        )
        .await;
        let activity = format!("rf-act-{}-{i}", unique_suffix());
        repo.upsert(&NewReaction {
            id: seiran_common::generate_snowflake_id(chrono::Utc::now()),
            post_id: post,
            actor_id: actor,
            reaction_type: "emoji",
            content,
            ap_activity_id: Some(&activity),
            at_uri: None,
            emoji_url: None,
        })
        .await
        .unwrap();
    }

    let mut contents: Vec<String> = repo
        .list_uses_by_actor(reactor)
        .await
        .unwrap()
        .into_iter()
        .map(|u| u.content)
        .collect();
    contents.sort();
    assert_eq!(contents, ["🎉", "👍"]);
}

/// 同じ (投稿, ユーザー) への同時の切り替えでも、各呼び出しが返す旧値は実際に上書きした
/// 行と一致する（新規作成扱いはちょうど1回、旧値の activity id は重複しない）。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn concurrent_reaction_switches_report_each_overwritten_row_once() {
    let pool = test_db_pool().await;
    let author = create_fixture_local_actor(&pool, "rcauthor").await;
    let reactor = create_fixture_local_actor(&pool, "rcreactor").await;
    let post = create_fixture_post(
        &pool,
        author,
        FixturePost {
            body: "r",
            ..Default::default()
        },
    )
    .await;

    let n = 12;
    let handles: Vec<_> = (0..n)
        .map(|i| {
            let pool = pool.clone();
            tokio::spawn(async move {
                let activity = format!("concurrent-{post}-{i}");
                PgReactionRepository::new(pool)
                    .upsert(&NewReaction {
                        id: seiran_common::generate_snowflake_id(chrono::Utc::now()),
                        post_id: post,
                        actor_id: reactor,
                        reaction_type: "emoji",
                        content: "👍",
                        ap_activity_id: Some(&activity),
                        at_uri: None,
                        emoji_url: None,
                    })
                    .await
                    .unwrap()
                    .previous
                    .map(|p| p.ap_activity_id.unwrap())
            })
        })
        .collect();
    let mut previous = Vec::new();
    for h in handles {
        previous.push(h.await.unwrap());
    }
    assert_eq!(
        previous.iter().filter(|p| p.is_none()).count(),
        1,
        "新規作成は1回だけ"
    );
    let mut overwritten: Vec<String> = previous.into_iter().flatten().collect();
    let total = overwritten.len();
    overwritten.sort();
    overwritten.dedup();
    assert_eq!(
        overwritten.len(),
        total,
        "同じ行を2回上書きしたと報告してはならない"
    );
}

/// 同時投票でも票数の加算が失われない（`increment_poll_votes`は単一UPDATEで加算する）。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn concurrent_poll_increments_are_not_lost() {
    let pool = test_db_pool().await;
    let author = create_fixture_local_actor(&pool, "rpauthor").await;
    let poll = serde_json::json!({"multiple": true, "options": [{"name": "A", "votes": 0}, {"name": "B", "votes": 0}]});
    let post = create_fixture_post(
        &pool,
        author,
        FixturePost {
            body: "poll",
            poll: Some(&poll),
            ..Default::default()
        },
    )
    .await;

    let n = 20;
    let handles: Vec<_> = (0..n)
        .map(|i| {
            let pool = pool.clone();
            tokio::spawn(async move {
                let mut tx = pool.begin().await.unwrap();
                let indexes: Vec<i32> = if i % 2 == 0 { vec![0] } else { vec![0, 1] };
                seiran_common::repository::poll::increment_poll_votes(&mut tx, post, &indexes)
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
            })
        })
        .collect();
    for h in handles {
        h.await.unwrap();
    }
    let poll: serde_json::Value = sqlx::query_scalar("SELECT poll FROM posts WHERE id = $1")
        .bind(post)
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(poll["options"][0]["votes"], n);
    assert_eq!(poll["options"][1]["votes"], n / 2);
}

/// 同一IPからの同時登録でも、アカウント作成枠は上限数までしか予約できず、取り消した枠は
/// 再び使える。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn account_creation_reservations_respect_limit_under_concurrency() {
    let pool = test_db_pool().await;
    // 他テストと衝突しない文書用アドレス帯（192.0.2.0/24）のうち、実行ごとに異なるもの。
    let ip = format!(
        "192.0.2.{}",
        (chrono::Utc::now().timestamp_subsec_nanos() % 250) + 1
    );
    sqlx::query("DELETE FROM account_creation_log WHERE ip_address = $1::inet")
        .bind(&ip)
        .execute(&pool)
        .await
        .unwrap();
    let since = chrono::Utc::now() - chrono::Duration::hours(1);
    let max = 3;

    let handles: Vec<_> = (0..10)
        .map(|_| {
            let pool = pool.clone();
            let ip = ip.clone();
            tokio::spawn(async move {
                PgAuthRateLimitRepository::new(pool)
                    .reserve_account_creation(&ip, since, max)
                    .await
                    .unwrap()
            })
        })
        .collect();
    let mut reserved = Vec::new();
    for h in handles {
        reserved.extend(h.await.unwrap());
    }
    assert_eq!(
        reserved.len(),
        max as usize,
        "上限を超えて予約できてはならない"
    );

    let repo = PgAuthRateLimitRepository::new(pool.clone());
    repo.cancel_account_creation(reserved[0]).await.unwrap();
    assert!(repo
        .reserve_account_creation(&ip, since, max)
        .await
        .unwrap()
        .is_some());
    assert!(repo
        .reserve_account_creation(&ip, since, max)
        .await
        .unwrap()
        .is_none());
}

/// 同時にピン留めしても上限（`MAX_PINNED_POSTS`）を超えて残らない。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn concurrent_pins_never_exceed_limit() {
    let pool = test_db_pool().await;
    let author = create_fixture_local_actor(&pool, "rpin").await;
    let mut post_ids = Vec::new();
    for _ in 0..(MAX_PINNED_POSTS + 5) {
        post_ids.push(
            create_fixture_post(
                &pool,
                author,
                FixturePost {
                    body: "p",
                    ..Default::default()
                },
            )
            .await,
        );
    }
    let handles: Vec<_> = post_ids
        .iter()
        .map(|&post_id| {
            let pool = pool.clone();
            tokio::spawn(async move {
                PgPinnedPostsRepository::new(pool)
                    .pin(author, post_id)
                    .await
                    .unwrap()
            })
        })
        .collect();
    for h in handles {
        h.await.unwrap();
    }
    let pinned = PgPinnedPostsRepository::new(pool.clone())
        .list_by_actor(author)
        .await
        .unwrap();
    assert_eq!(pinned.len() as i64, MAX_PINNED_POSTS);
}

/// 同じユーザー名での同時登録は1件だけ成功し、actor の無い users 行が残らない。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn concurrent_signups_with_same_username_leave_no_orphan_users() {
    let pool = test_db_pool().await;
    let username = format!("rdup{}", unique_suffix());
    let handles: Vec<_> = (0..6)
        .map(|i| {
            let pool = pool.clone();
            let username = username.clone();
            tokio::spawn(async move {
                seiran_common::repository::create_local_account(
                    &pool,
                    &format!("{username}-{i}@integration-test.invalid"),
                    "hash",
                    "user",
                    &seiran_common::repository::NewLocalActor {
                        id: seiran_common::generate_snowflake_id(chrono::Utc::now()),
                        username: &username,
                        domain: "localhost",
                        at_did: None,
                        at_signing_key_pem: None,
                        at_rotation_key_pem: None,
                        birth_date: None,
                    },
                    None,
                    None,
                )
                .await
                .is_ok()
            })
        })
        .collect();
    let mut successes = 0;
    for h in handles {
        if h.await.unwrap() {
            successes += 1;
        }
    }
    assert_eq!(successes, 1);
    let orphan_users: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM users u
         WHERE u.email LIKE $1
           AND NOT EXISTS (SELECT 1 FROM actors a WHERE a.user_id = u.id)",
    )
    .bind(format!("{username}-%"))
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(orphan_users, 0);
}

/// 承認制アカウントへの再フォロー操作で、成立済みのフォローが pending に降格しない
/// （`FollowRepository::upsert_pending`）。同時に複数回呼んでも状態は accepted のまま。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn concurrent_pending_upserts_never_downgrade_accepted_follow() {
    let pool = test_db_pool().await;
    let follower = create_fixture_local_actor(&pool, "rffollower").await;
    let target = create_fixture_local_actor(&pool, "rftarget").await;
    let repo = PgFollowRepository::new(pool.clone());
    repo.insert_accepted(follower, target).await.unwrap();

    let handles: Vec<_> = (0..8)
        .map(|_| {
            let pool = pool.clone();
            tokio::spawn(async move {
                PgFollowRepository::new(pool)
                    .upsert_pending(follower, target)
                    .await
                    .unwrap()
            })
        })
        .collect();
    for h in handles {
        assert_eq!(
            h.await.unwrap(),
            seiran_common::repository::follow::PendingFollowUpsert::AlreadyAccepted
        );
    }
    assert_eq!(
        repo.find_status(follower, target).await.unwrap().as_deref(),
        Some("accepted")
    );
}

/// フォロー/メンバーが多い（時間窓方式になる）ホーム・リストのタイムラインを小さい limit で
/// 遡り切ると、1h/24h/168h の各窓とその先（LATERAL）をまたいでも取りこぼし・重複なく
/// 対象の全投稿が新しい順に返ること。`since_id` 指定も同じ並びの先頭部分になること。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn feeds_with_many_targets_page_across_time_windows() {
    use chrono::{Duration, Utc};
    let pool = test_db_pool().await;
    let posts = PgPostRepository::new(pool.clone());
    let follows = PgFollowRepository::new(pool.clone());
    let lists = PgListRepository::new(pool.clone());
    let viewer = create_fixture_local_actor(&pool, "fwviewer").await;
    let stranger = create_fixture_local_actor(&pool, "fwstranger").await;
    let list_id = seiran_common::generate_snowflake_id(Utc::now());
    lists
        .create(list_id, viewer, "feed-windows", true, Utc::now())
        .await
        .unwrap();
    // 時間窓方式の閾値（feed.rs の LATERAL_MAX_TARGETS = 100）を超える数。ユーザー数上限に
    // 数えられないよう、ローカルアカウントではなくリモートアクターにする。
    let mut targets = Vec::new();
    for _ in 0..101 {
        let actor = seiran_common::generate_snowflake_id(Utc::now());
        sqlx::query(
            "INSERT INTO actors (id, actor_type, username, domain, created_at, updated_at)
             VALUES ($1, 'fedi', $2, 'feed-windows-test.invalid', NOW(), NOW())",
        )
        .bind(actor)
        .bind(format!("fwtarget{}", unique_suffix()))
        .execute(&pool)
        .await
        .unwrap();
        follows.insert_accepted(viewer, actor).await.unwrap();
        lists.add_member(list_id, actor, Utc::now()).await.unwrap();
        targets.push(actor);
    }

    let now = Utc::now();
    let ages = [
        Duration::minutes(10),
        Duration::minutes(20),
        Duration::minutes(30),
        Duration::hours(5),
        Duration::hours(6),
        Duration::days(3),
        Duration::days(4),
    ];
    let at = |age| FixturePost {
        body: "feed-windows",
        created_at: Some(now - age),
        ..FixturePost::default()
    };
    let mut home_expected = Vec::new();
    let mut list_expected = Vec::new();
    for (i, age) in ages.iter().copied().enumerate() {
        let id = create_fixture_post(&pool, targets[i], at(age)).await;
        home_expected.push(id);
        list_expected.push(id);
        // フォロー外の投稿は混ざらない。
        create_fixture_post(&pool, stranger, at(age)).await;
    }
    for i in 0..12 {
        let id =
            create_fixture_post(&pool, targets[i * 7], at(Duration::days(20 + i as i64))).await;
        home_expected.push(id);
        list_expected.push(id);
    }
    // 自分の投稿はホームにだけ出る。
    home_expected.push(create_fixture_post(&pool, viewer, at(Duration::hours(2))).await);
    // フォロー外への返信はホームに出ない（リストは返信先を問わない）。
    let stranger_post = create_fixture_post(&pool, stranger, at(Duration::hours(30))).await;
    let reply = create_fixture_post(
        &pool,
        targets[3],
        FixturePost {
            reply_to_post_id: Some(stranger_post),
            ..at(Duration::hours(29))
        },
    )
    .await;
    list_expected.push(reply);
    home_expected.sort_unstable_by(|a, b| b.cmp(a));
    list_expected.sort_unstable_by(|a, b| b.cmp(a));

    let mut home_seen = Vec::new();
    let mut until = None;
    loop {
        let page = ids(&posts
            .home_timeline(viewer, 4, until, None, false)
            .await
            .unwrap());
        if page.is_empty() {
            break;
        }
        until = page.last().copied();
        home_seen.extend(page);
    }
    assert_eq!(home_seen, home_expected, "home_timeline");

    let mut list_seen = Vec::new();
    let mut until = None;
    loop {
        let page = ids(&lists.timeline(list_id, 4, until, None).await.unwrap());
        if page.is_empty() {
            break;
        }
        until = page.last().copied();
        list_seen.extend(page);
    }
    assert_eq!(list_seen, list_expected, "list timeline");

    let since = home_expected[5];
    let newer = ids(&posts
        .home_timeline(viewer, 100, None, Some(since), false)
        .await
        .unwrap());
    assert_eq!(newer, home_expected[..5], "home_timeline since_id");
}

/// 削除済みポストの添付は孤児判定で参照に数えない。ただし削除の瞬間にメディアの
/// `last_uploaded_at` を更新して猶予期間を与え、削除して編集再投稿が添付を使い回せるようにする。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn deleted_post_media_is_kept_for_grace_period_then_orphaned() {
    use seiran_common::repository::maintenance::delete_media_file_if_orphaned;

    let pool = test_db_pool().await;
    let posts = PgPostRepository::new(pool.clone());
    let actor = create_fixture_local_actor(&pool, "rigc").await;
    let post_id = create_fixture_post(
        &pool,
        actor,
        FixturePost {
            body: "添付つき",
            ..FixturePost::default()
        },
    )
    .await;

    let provider_id: i64 = sqlx::query_scalar(
        "WITH existing AS (SELECT id FROM storage_providers WHERE name = 'integration-test'),
              inserted AS (
                  INSERT INTO storage_providers (name, endpoint, bucket, access_key, secret_key, public_url, is_active)
                  SELECT 'integration-test', 'https://s3.integration-test.invalid', 'test', 'test', 'test',
                         'https://media.integration-test.invalid', false
                  WHERE NOT EXISTS (SELECT 1 FROM existing)
                  RETURNING id
              )
         SELECT id FROM inserted UNION ALL SELECT id FROM existing",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let media_id = seiran_common::generate_snowflake_id(chrono::Utc::now());
    // 30日前にアップロードされた古いメディア（猶予期間の7日を大きく過ぎている）。
    sqlx::query(
        "INSERT INTO media_files (id, storage_provider_id, sha256, size, storage_key, last_uploaded_at)
         VALUES ($1, $2, $3, 1, $4, now() - INTERVAL '30 days')",
    )
    .bind(media_id)
    .bind(provider_id)
    .bind(format!("{:0>64}", media_id))
    .bind(format!("test/{media_id}.png"))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO post_attachments (post_id, media_file_id, position) VALUES ($1, $2, 0)",
    )
    .bind(post_id)
    .bind(media_id)
    .execute(&pool)
    .await
    .unwrap();

    assert!(
        !delete_media_file_if_orphaned(&pool, media_id)
            .await
            .unwrap(),
        "未削除ポストの添付は孤児ではない"
    );

    posts.soft_delete_by_id(post_id).await.unwrap();
    assert!(
        !delete_media_file_if_orphaned(&pool, media_id)
            .await
            .unwrap(),
        "削除直後は last_uploaded_at の更新で猶予期間内"
    );

    sqlx::query(
        "UPDATE media_files SET last_uploaded_at = now() - INTERVAL '8 days' WHERE id = $1",
    )
    .bind(media_id)
    .execute(&pool)
    .await
    .unwrap();
    assert!(
        delete_media_file_if_orphaned(&pool, media_id)
            .await
            .unwrap(),
        "削除済みポストの添付は猶予期間を過ぎれば孤児になる"
    );
}

/// Bsky 向けの変換版: 状態は `pending` → `ready` / `failed` にだけ進む。`ready` の変換版は
/// プロフィール材料（アバター・バナー）と `getBlob` の引き当てに使われ、保存画像が上限以下なら
/// 変換版があっても保存画像のままにする。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn bsky_variant_is_used_for_oversize_profile_images_only_when_ready() {
    use seiran_common::repository::media_bsky_variant::{self, ReadyVariant};

    let pool = test_db_pool().await;
    let actor = create_fixture_local_actor(&pool, "rvar").await;
    let provider_id: i64 = sqlx::query_scalar(
        "WITH existing AS (SELECT id FROM storage_providers WHERE name = 'integration-test'),
              inserted AS (
                  INSERT INTO storage_providers (name, endpoint, bucket, access_key, secret_key, public_url, is_active)
                  SELECT 'integration-test', 'https://s3.integration-test.invalid', 'test', 'test', 'test',
                         'https://media.integration-test.invalid', false
                  WHERE NOT EXISTS (SELECT 1 FROM existing)
                  RETURNING id
              )
         SELECT id FROM inserted UNION ALL SELECT id FROM existing",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let media_id = seiran_common::generate_snowflake_id(chrono::Utc::now());
    let stored_sha = format!("{:0>64}", media_id);
    sqlx::query(
        "INSERT INTO media_files (id, storage_provider_id, sha256, size, storage_key)
         VALUES ($1, $2, $3, 1500000, $4)",
    )
    .bind(media_id)
    .bind(provider_id)
    .bind(&stored_sha)
    .bind(format!("test/{media_id}.webp"))
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("UPDATE actors SET avatar_media_id = $1, banner_media_id = $1 WHERE id = $2")
        .bind(media_id)
        .bind(actor)
        .execute(&pool)
        .await
        .unwrap();

    // 変換版が無い・pending の間は保存画像の blob のまま。
    let material = seiran_common::repository::actor::atp_profile_material(&pool, actor)
        .await
        .unwrap();
    assert_eq!(material.avatar_sha256.as_deref(), Some(stored_sha.as_str()));
    assert!(media_bsky_variant::insert_pending(&pool, media_id)
        .await
        .unwrap());
    assert!(
        !media_bsky_variant::insert_pending(&pool, media_id)
            .await
            .unwrap(),
        "登録済みなら新規ではない"
    );
    let material = seiran_common::repository::actor::atp_profile_material(&pool, actor)
        .await
        .unwrap();
    assert_eq!(material.banner_sha256.as_deref(), Some(stored_sha.as_str()));
    assert_eq!(
        media_bsky_variant::actors_using_as_profile_image(&pool, media_id)
            .await
            .unwrap(),
        vec![actor]
    );

    let variant_sha = format!("{:f>64}", media_id);
    let variant = ReadyVariant {
        sha256: &variant_sha,
        size: 900_000,
        mime_type: "image/webp",
        width: 600,
        height: 600,
        storage_provider_id: provider_id,
        storage_key: "bsky-variants/test.webp",
    };
    assert!(media_bsky_variant::mark_ready(&pool, media_id, &variant)
        .await
        .unwrap());
    assert!(
        !media_bsky_variant::mark_ready(&pool, media_id, &variant)
            .await
            .unwrap(),
        "ready の行は上書きしない"
    );
    media_bsky_variant::mark_failed(&pool, media_id)
        .await
        .unwrap();
    let rows = media_bsky_variant::find_many(&pool, &[media_id])
        .await
        .unwrap();
    assert_eq!(
        rows[0].status, "ready",
        "failed への更新は pending のときだけ"
    );

    let material = seiran_common::repository::actor::atp_profile_material(&pool, actor)
        .await
        .unwrap();
    assert_eq!(
        material.avatar_sha256.as_deref(),
        Some(variant_sha.as_str())
    );
    assert_eq!(material.avatar_size, Some(900_000));
    assert_eq!(material.banner_mime_type.as_deref(), Some("image/webp"));
    let (_, url) = media_bsky_variant::public_location_by_sha256(&pool, &variant_sha)
        .await
        .unwrap()
        .expect("getBlob が変換版を引ける");
    assert!(url.ends_with("/bsky-variants/test.webp"));

    // 保存画像が上限以下なら、変換版があっても使わない。
    sqlx::query("UPDATE media_files SET size = 800000 WHERE id = $1")
        .bind(media_id)
        .execute(&pool)
        .await
        .unwrap();
    let material = seiran_common::repository::actor::atp_profile_material(&pool, actor)
        .await
        .unwrap();
    assert_eq!(material.avatar_sha256.as_deref(), Some(stored_sha.as_str()));
}

/// 投稿画像の解決: 2MB 以下はそのまま、超えるものは変換版（未登録なら変換待ちとして登録）を使い、
/// 未完了なら `Pending`、変換できなければ `Failed` になる。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn post_images_resolve_to_variants_when_oversize() {
    use seiran_common::atp::image_embed::{resolve_post_images, ImagesState};
    use seiran_common::repository::media_bsky_variant::{self, ReadyVariant};
    use seiran_common::repository::media_file::embed_candidates;

    let pool = test_db_pool().await;
    let provider_id: i64 = sqlx::query_scalar(
        "WITH existing AS (SELECT id FROM storage_providers WHERE name = 'integration-test'),
              inserted AS (
                  INSERT INTO storage_providers (name, endpoint, bucket, access_key, secret_key, public_url, is_active)
                  SELECT 'integration-test', 'https://s3.integration-test.invalid', 'test', 'test', 'test',
                         'https://media.integration-test.invalid', false
                  WHERE NOT EXISTS (SELECT 1 FROM existing)
                  RETURNING id
              )
         SELECT id FROM inserted UNION ALL SELECT id FROM existing",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut ids = Vec::new();
    for size in [500_000i64, 3_000_000] {
        let id = seiran_common::generate_snowflake_id(chrono::Utc::now());
        sqlx::query(
            "INSERT INTO media_files (id, storage_provider_id, sha256, size, mime_type, storage_key)
             VALUES ($1, $2, $3, $4, 'image/webp', $5)",
        )
        .bind(id)
        .bind(provider_id)
        .bind(format!("{:0>64}", id))
        .bind(size)
        .bind(format!("test/{id}.webp"))
        .execute(&pool)
        .await
        .unwrap();
        ids.push(id);
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    let (small, large) = (ids[0], ids[1]);
    let rows = embed_candidates(&pool, &ids).await.unwrap();

    let first = resolve_post_images(&pool, &rows).await.unwrap();
    assert!(matches!(first.state, ImagesState::Pending(id) if id == large));
    assert_eq!(
        first.to_convert,
        vec![large],
        "変換版が無ければ変換待ちとして登録する"
    );
    let again = resolve_post_images(&pool, &rows).await.unwrap();
    assert!(again.to_convert.is_empty(), "登録は1回だけ");

    let variant_sha = format!("{:f>64}", large);
    media_bsky_variant::mark_ready(
        &pool,
        large,
        &ReadyVariant {
            sha256: &variant_sha,
            size: 1_800_000,
            mime_type: "image/webp",
            width: 1024,
            height: 768,
            storage_provider_id: provider_id,
            storage_key: "bsky-variants/post.webp",
        },
    )
    .await
    .unwrap();
    let ready = resolve_post_images(&pool, &rows).await.unwrap();
    let ImagesState::Ready(images) = ready.state else {
        panic!("変換版が ready なら Ready");
    };
    assert_eq!(images.len(), 2);
    assert_eq!(images[0].size, 500_000, "上限以下は保存画像のまま");
    assert_eq!(images[1].sha256_hex, variant_sha, "超過は変換版の blob");
    assert_eq!((images[1].width, images[1].height), (1024, 768));
    assert_ne!(small, large);

    sqlx::query("UPDATE media_bsky_variants SET status = 'failed' WHERE media_file_id = $1")
        .bind(large)
        .execute(&pool)
        .await
        .unwrap();
    let failed = resolve_post_images(&pool, &rows).await.unwrap();
    assert!(matches!(failed.state, ImagesState::Failed));
}

/// 設定の保存は開いた時点からの差分をロック中の現在値に当てる（`seiran_common::edit_diff`）。
/// 別の画面が同じ項目を別の値にしていたら何も変えずに衝突、同じ値にしていたら通る。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn list_update_applies_edit_or_conflicts() {
    use seiran_common::edit_diff::{Edit, EditConflict};
    use seiran_common::repository::ListEdit;

    let pool = test_db_pool().await;
    let lists = PgListRepository::new(pool.clone());
    let owner = create_fixture_local_actor(&pool, "edowner").await;
    let list_id = seiran_common::generate_snowflake_id(chrono::Utc::now());
    lists
        .create(list_id, owner, "a", false, chrono::Utc::now())
        .await
        .unwrap();
    let change = |from: &str, to: &str| Edit::Change {
        from: from.to_string(),
        to: to.to_string(),
    };

    // 画面A: a → b（誰も変えていないので通る）
    let updated = lists
        .update(
            list_id,
            owner,
            ListEdit {
                name: Some(change("a", "b")),
                is_public: None,
            },
        )
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(updated.name, "b");

    // 画面B: 開いた時点の a → c は、現在値 b と食い違うので衝突し、公開設定も変えない
    let conflict = lists
        .update(
            list_id,
            owner,
            ListEdit {
                name: Some(change("a", "c")),
                is_public: Some(Edit::Change {
                    from: false,
                    to: true,
                }),
            },
        )
        .await
        .unwrap();
    assert!(matches!(conflict, Err(EditConflict)));
    let row = lists.find_by_id(list_id).await.unwrap().unwrap();
    assert_eq!((row.name.as_str(), row.is_public), ("b", false));

    // 画面C: a → b（別の画面と同じ値）は通る
    assert!(lists
        .update(
            list_id,
            owner,
            ListEdit {
                name: Some(change("a", "b")),
                is_public: None,
            },
        )
        .await
        .unwrap()
        .is_ok());
}

/// サイト設定の差分は全項目を1トランザクションで当て、1つでも衝突したら何も保存しない。
/// テキストは別の画面の変更と行単位でマージされる。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn site_settings_update_with_merges_text_and_is_all_or_nothing() {
    use seiran_common::edit_diff::{Edit, EditConflict};
    use seiran_common::repository::{PgSiteSettingsRepository, SiteSettingsRepository};

    let pool = test_db_pool().await;
    let settings = PgSiteSettingsRepository::new(pool.clone());
    let suffix = unique_suffix();
    let text_key = format!("edit_test_text_{suffix}");
    let value_key = format!("edit_test_value_{suffix}");
    settings.set(&text_key, "one\ntwo\nthree\n").await.unwrap();
    settings.set(&value_key, "2").await.unwrap();

    // 別の画面が1行目を変えた後で、開いた時点の内容から3行目を変えて保存する
    settings.set(&text_key, "ONE\ntwo\nthree\n").await.unwrap();
    let (tk, vk) = (text_key.clone(), value_key.clone());
    let saved = settings
        .update_with(Box::new(move |current| {
            let text = Edit::Change {
                from: "one\ntwo\nthree\n".to_string(),
                to: "one\ntwo\nTHREE\n".to_string(),
            }
            .apply_text(&current[&tk])?;
            let value = Edit::Change {
                from: "2".to_string(),
                to: "1".to_string(),
            }
            .apply_value(&current[&vk])?;
            Ok(vec![(tk, text), (vk, value)])
        }))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(saved[&text_key], "ONE\ntwo\nTHREE\n");
    assert_eq!(saved[&value_key], "1");

    // 値 2 → 3 は現在値 1 と食い違うので衝突し、同時に送ったテキストも保存されない
    let (tk, vk) = (text_key.clone(), value_key.clone());
    let conflict = settings
        .update_with(Box::new(move |current| {
            let text = Edit::Set("changed".to_string()).apply_text(&current[&tk])?;
            let value = Edit::Change {
                from: "2".to_string(),
                to: "3".to_string(),
            }
            .apply_value(&current[&vk])?;
            Ok(vec![(tk, text), (vk, value)])
        }))
        .await
        .unwrap();
    assert!(matches!(conflict, Err(EditConflict)));
    assert_eq!(
        settings.get(&text_key).await.unwrap().as_deref(),
        Some("ONE\ntwo\nTHREE\n")
    );

    sqlx::query("DELETE FROM site_settings WHERE key = ANY($1)")
        .bind(vec![text_key, value_key])
        .execute(&pool)
        .await
        .unwrap();
}

/// ユーザー操作メニューからのロール変更は、メニューを開いた時点のロールからの差分で当てる。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn change_actor_role_conflicts_when_changed_elsewhere() {
    use seiran_common::edit_diff::Edit;
    use seiran_common::repository::moderation::{change_actor_role, ChangeRoleOutcome};

    let pool = test_db_pool().await;
    let actor = create_fixture_local_actor(&pool, "edrole").await;
    let changeable = ["quarantine", "silence", "user"];
    let change = |from: &str, to: &str| Edit::Change {
        from: from.to_string(),
        to: to.to_string(),
    };
    assert_eq!(
        change_actor_role(&pool, actor, &change("user", "silence"), &changeable, 0)
            .await
            .unwrap(),
        ChangeRoleOutcome::Changed
    );
    // 別の画面が silence にした後、user を見ていた画面から quarantine にしようとした
    assert_eq!(
        change_actor_role(&pool, actor, &change("user", "quarantine"), &changeable, 0)
            .await
            .unwrap(),
        ChangeRoleOutcome::EditConflict
    );
}

/// 予約の編集は、読んだ時点の revision のままのときだけ書く。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn scheduled_post_update_if_revision_rejects_stale_revision() {
    use seiran_common::repository::scheduled_post as repo;

    let pool = test_db_pool().await;
    let actor = create_fixture_local_actor(&pool, "edsched").await;
    let at = chrono::Utc::now() + chrono::Duration::hours(1);
    let row = repo::insert_if_under_limit(
        &pool,
        seiran_common::generate_snowflake_id(chrono::Utc::now()),
        actor,
        &serde_json::json!({"text": "a"}),
        at,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    let updated = repo::update_if_revision(
        &pool,
        row.id,
        actor,
        &serde_json::json!({"text": "b"}),
        at,
        row.revision,
    )
    .await
    .unwrap()
    .expect("読んだ時点の revision なら書ける");
    assert!(repo::update_if_revision(
        &pool,
        row.id,
        actor,
        &serde_json::json!({"text": "c"}),
        at,
        row.revision,
    )
    .await
    .unwrap()
    .is_none());
    let current = repo::find_for_actor(&pool, row.id, actor)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(current.request["text"], "b");
    assert_eq!(current.revision, updated.revision);
}

/// フォロー中の人がミュート相手の投稿をリポストしても、ホーム・ソーシャル・ローカル・
/// グローバルのどのタイムラインにも出ない。ミュートしていない閲覧者には出る。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn reposts_of_muted_authors_posts_are_hidden_from_timelines() {
    let pool = test_db_pool().await;
    let posts = PgPostRepository::new(pool.clone());
    let follows = PgFollowRepository::new(pool.clone());
    let viewer = create_fixture_local_actor(&pool, "rmviewer").await;
    let other_viewer = create_fixture_local_actor(&pool, "rmother").await;
    let reposter = create_fixture_local_actor(&pool, "rmreposter").await;
    let muted = create_fixture_local_actor(&pool, "rmmuted").await;
    for v in [viewer, other_viewer] {
        follows.insert_accepted(v, reposter).await.unwrap();
    }
    sqlx::query("INSERT INTO mutes (muter_actor_id, muted_actor_id) VALUES ($1, $2)")
        .bind(viewer)
        .bind(muted)
        .execute(&pool)
        .await
        .unwrap();
    let original = create_fixture_post(
        &pool,
        muted,
        FixturePost {
            body: "ミュート相手の投稿",
            ..FixturePost::default()
        },
    )
    .await;
    let repost = create_fixture_post(
        &pool,
        reposter,
        FixturePost {
            body: "",
            ..FixturePost::default()
        },
    )
    .await;
    sqlx::query("UPDATE posts SET repost_of_post_id = $2 WHERE id = $1")
        .bind(repost)
        .bind(original)
        .execute(&pool)
        .await
        .unwrap();

    for (who, expected) in [(viewer, false), (other_viewer, true)] {
        let home = posts
            .home_timeline(who, 50, None, None, false)
            .await
            .unwrap();
        assert_eq!(ids(&home).contains(&repost), expected, "home viewer={who}");
        let social = posts
            .social_timeline(who, 50, None, None, false)
            .await
            .unwrap();
        assert_eq!(
            ids(&social).contains(&repost),
            expected,
            "social viewer={who}"
        );
        let local = posts
            .local_timeline(Some(who), 50, None, None, false)
            .await
            .unwrap();
        assert_eq!(
            ids(&local).contains(&repost),
            expected,
            "local viewer={who}"
        );
        let global = posts
            .global_timeline(Some(who), 50, None, None, false)
            .await
            .unwrap();
        assert_eq!(
            ids(&global).contains(&repost),
            expected,
            "global viewer={who}"
        );
    }
}

/// リモート絵文字の一覧が、`last_seen_at`・`id` のどちらのカーソルでも抜け・重複なく続き、
/// キーワードの `_` をワイルドカードとして扱わないこと。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn remote_emoji_lists_page_without_gaps() {
    let pool = test_db_pool().await;
    let repo = PgRemoteEmojiRepository::new(pool.clone());
    let suffix = unique_suffix();
    let host = format!("{suffix}.example");
    let keyword = format!("a_{suffix}");
    for prefix in ["one", "two", "three"] {
        repo.upsert_seen(
            &format!("{prefix}{keyword}"),
            &host,
            "https://example.com/e.png",
            &[],
            None,
        )
        .await
        .unwrap();
    }
    // タグでの一致と、`_` をワイルドカード扱いすると一致してしまう名前。
    let tags = [keyword.clone()];
    repo.upsert_seen("tagged", &host, "https://example.com/e.png", &tags, None)
        .await
        .unwrap();
    let decoy = format!("ax{suffix}");
    repo.upsert_seen(&decoy, &host, "https://example.com/e.png", &[], None)
        .await
        .unwrap();
    // 同時刻の行は id で順序が決まる。
    sqlx::query("UPDATE remote_emojis SET last_seen_at = now() WHERE domain = $1")
        .bind(&host)
        .execute(&pool)
        .await
        .unwrap();

    let all = repo.list_recent(Some(&keyword), None, 100).await.unwrap();
    assert_eq!(all.len(), 4);
    assert!(all.iter().all(|r| r.shortcode != decoy));
    let expected: Vec<i64> = all.iter().map(|r| r.id).collect();

    // 空白（全角スペースを含む）区切りの単語は AND。単語ごとに shortcode・タグのどちらに
    // 一致してもよい。
    for (query, want) in [
        (format!("one {keyword}"), vec![format!("one{keyword}")]),
        (format!("{keyword}　TWO"), vec![format!("two{keyword}")]),
        (format!("tagged {keyword}"), vec!["tagged".to_owned()]),
        (format!("one two {keyword}"), vec![]),
    ] {
        let rows = repo.list_recent(Some(&query), None, 100).await.unwrap();
        let found: Vec<_> = rows.into_iter().map(|r| r.shortcode).collect();
        assert_eq!(found, want, "query={query}");
    }

    let mut paged = Vec::new();
    let mut until = None;
    loop {
        let rows = repo.list_recent(Some(&keyword), until, 3).await.unwrap();
        let Some(last) = rows.last() else { break };
        until = Some((last.last_seen_at, last.id));
        paged.extend(rows.iter().map(|r| r.id));
    }
    assert_eq!(paged, expected);

    let upper_host = host.to_uppercase();
    let page = |since_id, until_id| RemoteEmojiIdPage {
        keyword: Some(&keyword),
        host: Some(&upper_host),
        since_id,
        until_id,
        limit: 2,
    };
    let mut asc = expected;
    asc.sort_unstable();
    for (since_id, until_id, want) in [
        (None, None, vec![asc[3], asc[2]]),
        (None, Some(asc[2]), vec![asc[1], asc[0]]),
        (Some(asc[0]), None, vec![asc[1], asc[2]]),
        (Some(asc[0]), Some(asc[3]), vec![asc[2], asc[1]]),
    ] {
        let rows = repo.list_by_id(page(since_id, until_id)).await.unwrap();
        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), want);
    }
}

/// 表示中の絵文字からカタログを引くとき、画像 URL の一致・ライセンスのある行・ドメインの一致の
/// 順に優先し、手がかりが無ければ何も返さないこと。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn remote_emoji_find_displayed_prefers_same_image_with_license() {
    let repo = PgRemoteEmojiRepository::new(test_db_pool().await);
    let suffix = unique_suffix();
    let code = format!("disp{suffix}");
    let (origin, relayed, other) = (
        format!("origin{suffix}.example"),
        format!("relayed{suffix}.example"),
        format!("other{suffix}.example"),
    );
    let (image, other_image) = ("https://example.com/a.png", "https://example.com/b.png");
    let tags = ["猫".to_owned()];
    repo.upsert_seen(&code, &origin, image, &tags, Some("CC BY 4.0"))
        .await
        .unwrap();
    repo.upsert_seen(&code, &relayed, image, &[], None)
        .await
        .unwrap();
    repo.upsert_seen(&code, &other, other_image, &[], Some("CC0"))
        .await
        .unwrap();

    let found = |url: &'static str, domain: Option<String>| {
        let (repo, code) = (&repo, &code);
        async move {
            repo.find_displayed(code, url, domain.as_deref())
                .await
                .unwrap()
                .map(|r| (r.domain, r.license))
        }
    };
    let by_origin = Some((origin, Some("CC BY 4.0".to_owned())));
    assert_eq!(found(image, None).await, by_origin);
    assert_eq!(found(image, Some(other.clone())).await, by_origin);
    let replaced = "https://example.com/replaced.png";
    assert_eq!(
        found(replaced, Some(other.clone())).await,
        Some((other, Some("CC0".to_owned())))
    );
    assert_eq!(found(replaced, None).await, None);
}

/// カテゴリの改名は、画面の知らない間に加わった絵文字ごと改名し、別の画面の変更（移動・改名・
/// 同名カテゴリの作成）と重なったら何も変えないこと。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn emoji_category_rename_detects_concurrent_changes() {
    let pool = test_db_pool().await;
    let repo = PgEmojiRepository::new(pool.clone());
    let provider_id: i64 = sqlx::query_scalar(
        "INSERT INTO storage_providers (name, endpoint, bucket, access_key, secret_key, public_url, is_active)
         VALUES ('category-rename-test', 'https://s3.integration-test.invalid', 'test', 'test', 'test',
                 'https://media.integration-test.invalid', false)
         RETURNING id",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let suffix = unique_suffix();
    let name = |n: &str| format!("{n}{suffix}");
    let (old, new, other) = (name("old"), name("new"), name("other"));
    let mut ids = Vec::new();
    for (i, category) in [&old, &old, &old, &other].into_iter().enumerate() {
        let id = seiran_common::generate_snowflake_id(chrono::Utc::now());
        sqlx::query(
            "INSERT INTO media_files (id, storage_provider_id, sha256, size, storage_key)
             VALUES ($1, $2, $3, 1, $4)",
        )
        .bind(id)
        .bind(provider_id)
        .bind(format!("{id:0>64}"))
        .bind(format!("test/{id}.webp"))
        .execute(&pool)
        .await
        .unwrap();
        repo.insert(
            id,
            &name(&format!("cat{i}_")),
            id,
            Some(category),
            &[],
            None,
        )
        .await
        .unwrap();
        ids.push(id);
    }
    let rename = |from: &str, to: &str, emoji_ids: &[i64], merge: bool| {
        let (repo, from, to, emoji_ids) =
            (&repo, from.to_owned(), to.to_owned(), emoji_ids.to_vec());
        async move {
            repo.rename_category(CategoryRename {
                from: &from,
                to: &to,
                emoji_ids: &emoji_ids,
                merge,
            })
            .await
            .unwrap()
            .ok()
        }
    };
    let categories = || async {
        sqlx::query_scalar::<_, Option<String>>(
            "SELECT category FROM custom_emojis WHERE id = ANY($1) ORDER BY id",
        )
        .bind(&ids)
        .fetch_all(&pool)
        .await
        .unwrap()
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect::<Vec<_>>()
    };

    // 3つ目は画面の知らない間に加わった絵文字。
    assert_eq!(rename(&old, &new, &ids[..2], false).await, Some(3));
    let renamed = vec![new.clone(), new.clone(), new.clone(), other.clone()];
    assert_eq!(categories().await, renamed);
    // 改名済みなのに古い名前からほかの名前へ変えようとした。
    assert_eq!(rename(&old, &name("x"), &ids[..2], false).await, None);
    // 画面の知らない同名カテゴリへは混ぜない。
    assert_eq!(rename(&new, &other, &ids[..3], false).await, None);
    assert_eq!(categories().await, renamed);

    // 1つがほかのカテゴリへ移されていたら、残りも変えない。
    let moved = EmojiEdit {
        category: Some(seiran_common::edit_diff::Edit::Set(other.clone())),
        tags: None,
        license: None,
    };
    repo.update(ids[0], moved).await.unwrap().unwrap();
    assert_eq!(rename(&new, &old, &ids[..3], false).await, None);
    assert_eq!(categories().await[1], new);

    assert_eq!(rename(&new, &other, &ids[1..3], true).await, Some(2));
    assert_eq!(categories().await, vec![other.clone(); 4]);

    for id in &ids {
        repo.delete(*id).await.unwrap();
    }
    sqlx::query("DELETE FROM media_files WHERE id = ANY($1)")
        .bind(&ids)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM storage_providers WHERE id = $1")
        .bind(provider_id)
        .execute(&pool)
        .await
        .unwrap();
}
