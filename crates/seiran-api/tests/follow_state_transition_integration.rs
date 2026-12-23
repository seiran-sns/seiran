//! `PgFollowRepository` の状態遷移（pending → accepted → 取り消し）の結合テスト。
//!
//! `follows.follower_actor_id`/`target_actor_id` は `actors(id)` への FK（`ON DELETE CASCADE`）
//! を持つため、テスト専用の actor 行を作ってから検証し、最後に actor 行ごと削除して
//! 後始末する（`ON DELETE CASCADE` で follows 行も一緒に消える）。
//!
//! 接続先DB・実行手順は `tests/support/mod.rs` のモジュールdoc参照（結合テスト専用DB
//! `seiran_e2e` 必須）。
//!
//! ```sh
//! POSTGRES_USER=seiran_e2e POSTGRES_PASSWORD=seiran_e2e POSTGRES_DB=seiran_e2e DB_PORT=5433 \
//!   cargo test -p seiran-api --test follow_state_transition_integration -- --ignored
//! ```

mod support;

use std::sync::Arc;

use seiran_common::follow_approval::requires_approval;
use seiran_common::repository::follow::PendingFollowUpsert;
use seiran_common::repository::{
    ActorRepository, FollowApprovalSettings, FollowRepository, PgActorRepository,
    PgFollowRepository,
};
use support::test_db_pool;

/// テスト用の使い捨て actor 2 件（follower/target）を作り、
/// テスト終了時に呼ぶべき削除クロージャ用の ID を返す。
async fn create_test_actor_pair(pool: &sqlx::PgPool, test_name: &str) -> (i64, i64) {
    // Snowflake の値域と衝突しないよう、テスト専用の大きな固定帯 + タイムスタンプ + テスト名で
    // 一意化する（タイムスタンプだけだと、並列実行された別テストが同じミリ秒に作成して衝突する）。
    let name_hash = test_name
        .bytes()
        .fold(0_i64, |h, b| (h * 31 + i64::from(b)) % 1_000);
    let base = 950_000_000_000_i64
        + (chrono::Utc::now().timestamp_millis() % 1_000_000) * 1_000
        + name_hash;
    let follower_id = base * 10;
    let target_id = base * 10 + 1;

    for (id, role) in [(follower_id, "follower"), (target_id, "target")] {
        sqlx::query(
            "INSERT INTO actors (id, actor_type, username, domain, created_at, updated_at)
             VALUES ($1, 'fedi', $2, $3, NOW(), NOW())",
        )
        .bind(id)
        .bind(format!("test-{}-{}-{}", test_name, role, id))
        .bind("follow-state-test.invalid")
        .execute(pool)
        .await
        .expect("テスト用 actor 作成に失敗");
    }
    (follower_id, target_id)
}

async fn cleanup_test_actors(pool: &sqlx::PgPool, follower_id: i64, target_id: i64) {
    sqlx::query("DELETE FROM actors WHERE id = ANY($1)")
        .bind([follower_id, target_id])
        .execute(pool)
        .await
        .expect("テスト用 actor 削除に失敗");
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn pending_to_accepted_to_removed() {
    let pool = test_db_pool().await;
    let (follower_id, target_id) = create_test_actor_pair(&pool, "pending_accept").await;
    let repo = PgFollowRepository::new(pool.clone());

    // 初期状態: フォロー関係なし
    assert_eq!(
        repo.find_status(follower_id, target_id).await.unwrap(),
        None
    );

    // upsert_pending: 新規挿入は Inserted を返し、status は pending になる
    let inserted = repo.upsert_pending(follower_id, target_id).await.unwrap();
    assert_eq!(inserted, PendingFollowUpsert::Inserted);
    assert_eq!(
        repo.find_status(follower_id, target_id)
            .await
            .unwrap()
            .as_deref(),
        Some("pending")
    );

    // 同じ組で再度 upsert_pending すると「既存」扱いで AlreadyPending
    let inserted_again = repo.upsert_pending(follower_id, target_id).await.unwrap();
    assert_eq!(inserted_again, PendingFollowUpsert::AlreadyPending);

    // accept: pending → accepted。影響行数は1
    let affected = repo.accept(follower_id, target_id).await.unwrap();
    assert_eq!(affected, 1);
    assert_eq!(
        repo.find_status(follower_id, target_id)
            .await
            .unwrap()
            .as_deref(),
        Some("accepted")
    );

    // 既に accepted な関係を再度 accept しても冪等（0行 or エラーにならない）に近い挙動を確認
    // （UPDATE ... WHERE status='pending' 相当の実装なら2回目は0件更新になる想定）。
    let affected_again = repo.accept(follower_id, target_id).await.unwrap();
    assert_eq!(
        affected_again, 0,
        "既に accepted な関係への再 accept は0件更新のはず（pending 限定の UPDATE）"
    );

    // 承認制アカウントを再度フォロー操作しても、成立済みのフォローは pending に降格しない。
    let upsert_after_accept = repo.upsert_pending(follower_id, target_id).await.unwrap();
    assert_eq!(upsert_after_accept, PendingFollowUpsert::AlreadyAccepted);
    assert_eq!(
        repo.find_status(follower_id, target_id)
            .await
            .unwrap()
            .as_deref(),
        Some("accepted")
    );

    // delete_by_actors: フォロー取り消し
    repo.delete_by_actors(follower_id, target_id).await.unwrap();
    assert_eq!(
        repo.find_status(follower_id, target_id).await.unwrap(),
        None
    );

    cleanup_test_actors(&pool, follower_id, target_id).await;
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn insert_accepted_is_idempotent_for_remote_follow_receipt() {
    let pool = test_db_pool().await;
    let (follower_id, target_id) = create_test_actor_pair(&pool, "insert_accepted").await;
    let repo = PgFollowRepository::new(pool.clone());

    // insert_accepted: リモートからの Follow 受信を模す（最初から accepted で入る）
    repo.insert_accepted(follower_id, target_id).await.unwrap();
    assert_eq!(
        repo.find_status(follower_id, target_id)
            .await
            .unwrap()
            .as_deref(),
        Some("accepted")
    );

    // 重複受信（リトライ等）しても何も起きない（エラーにならず、状態も変わらない）
    repo.insert_accepted(follower_id, target_id).await.unwrap();
    assert_eq!(
        repo.find_status(follower_id, target_id)
            .await
            .unwrap()
            .as_deref(),
        Some("accepted")
    );

    cleanup_test_actors(&pool, follower_id, target_id).await;
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn delete_by_actors_on_nonexistent_relation_is_a_no_op() {
    let pool = test_db_pool().await;
    let (follower_id, target_id) = create_test_actor_pair(&pool, "delete_noop").await;
    let repo = PgFollowRepository::new(pool.clone());

    // フォロー関係を作らずに削除を呼んでもエラーにならない（Undo の二重受信等を想定）。
    repo.delete_by_actors(follower_id, target_id).await.unwrap();
    assert_eq!(
        repo.find_status(follower_id, target_id).await.unwrap(),
        None
    );

    cleanup_test_actors(&pool, follower_id, target_id).await;
}

/// `find_statuses_by_followers_among`（`find_statuses_among`の逆方向、Misskey互換API
/// `isFollowed`算出用）の往復動作を検証する。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn find_statuses_by_followers_among_returns_reverse_direction_statuses() {
    let pool = test_db_pool().await;
    let (follower_id, target_id) = create_test_actor_pair(&pool, "reverse_statuses").await;
    let repo = PgFollowRepository::new(pool.clone());

    // フォロー関係が無ければ結果に含まれない。
    let statuses = repo
        .find_statuses_by_followers_among(target_id, &[follower_id])
        .await
        .unwrap();
    assert!(statuses.is_empty());

    repo.upsert_pending(follower_id, target_id).await.unwrap();
    let statuses = repo
        .find_statuses_by_followers_among(target_id, &[follower_id])
        .await
        .unwrap();
    assert_eq!(
        statuses.get(&follower_id).map(String::as_str),
        Some("pending")
    );

    repo.accept(follower_id, target_id).await.unwrap();
    let statuses = repo
        .find_statuses_by_followers_among(target_id, &[follower_id])
        .await
        .unwrap();
    assert_eq!(
        statuses.get(&follower_id).map(String::as_str),
        Some("accepted")
    );

    // 方向を間違えると（target視点ではなくfollower視点）ヒットしないことも確認する。
    let wrong_direction = repo
        .find_statuses_by_followers_among(follower_id, &[target_id])
        .await
        .unwrap();
    assert!(wrong_direction.is_empty());

    cleanup_test_actors(&pool, follower_id, target_id).await;
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn set_atp_rkey_writes_only_once() {
    let pool = test_db_pool().await;
    let (follower_id, target_id) = create_test_actor_pair(&pool, "rkey_once").await;
    let repo = PgFollowRepository::new(pool.clone());

    assert!(repo
        .insert_accepted_with_rkey(follower_id, target_id, None)
        .await
        .unwrap());
    // 先に書いた側だけが記録でき、後から来た側は false（自分のレコードを取り消す合図）。
    assert!(repo
        .set_atp_rkey(follower_id, target_id, "first")
        .await
        .unwrap());
    assert!(!repo
        .set_atp_rkey(follower_id, target_id, "second")
        .await
        .unwrap());
    assert_eq!(
        repo.find_atp_rkey(follower_id, target_id)
            .await
            .unwrap()
            .as_deref(),
        Some("first")
    );

    cleanup_test_actors(&pool, follower_id, target_id).await;
}

#[tokio::test]
#[ignore = "実DBが必要"]
async fn local_follows_missing_atp_record_requires_both_dids() {
    let pool = test_db_pool().await;
    let (follower_id, target_id) = create_test_actor_pair(&pool, "missing_record").await;
    let repo = PgFollowRepository::new(pool.clone());
    sqlx::query("UPDATE actors SET actor_type = 'local' WHERE id = ANY($1)")
        .bind([follower_id, target_id])
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE actors SET at_did = 'did:plc:test-follower-' || id WHERE id = $1")
        .bind(follower_id)
        .execute(&pool)
        .await
        .unwrap();
    repo.insert_accepted_with_rkey(follower_id, target_id, None)
        .await
        .unwrap();

    let find = || async {
        seiran_common::repository::follow::local_follows_missing_atp_record(&pool, Some(target_id))
            .await
            .unwrap()
    };
    // 相手がまだ DID を持たない間は対象にしない。
    assert!(find().await.is_empty());

    let target_did = format!("did:plc:test-target-{target_id}");
    sqlx::query("UPDATE actors SET at_did = $2 WHERE id = $1")
        .bind(target_id)
        .bind(&target_did)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(find().await, vec![(follower_id, target_id, target_did)]);

    // 記録済みになれば対象から外れる。
    repo.set_atp_rkey(follower_id, target_id, "rkey")
        .await
        .unwrap();
    assert!(find().await.is_empty());

    cleanup_test_actors(&pool, follower_id, target_id).await;
}

/// 承認待ちのままの相手が送り直した Follow を成立させるとき、残っていた行が昇格する。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn insert_or_promote_accepted_promotes_pending() {
    let pool = test_db_pool().await;
    let (follower_id, target_id) = create_test_actor_pair(&pool, "promote_pending").await;
    let repo = PgFollowRepository::new(pool.clone());

    repo.upsert_pending(follower_id, target_id).await.unwrap();
    // 2回目は成立済みの行への再実行（何も起きない）
    for _ in 0..2 {
        repo.insert_or_promote_accepted(follower_id, target_id)
            .await
            .unwrap();
        assert_eq!(
            repo.find_status(follower_id, target_id)
                .await
                .unwrap()
                .as_deref(),
            Some("accepted")
        );
    }

    cleanup_test_actors(&pool, follower_id, target_id).await;
}

/// 自動承認は「承認制・設定 ON・本人が相手を accepted でフォロー中」がそろったときだけ効く。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn auto_accept_followed_skips_approval_only_for_followed_users() {
    let pool = test_db_pool().await;
    let (follower_id, target_id) = create_test_actor_pair(&pool, "auto_accept").await;
    let actors = PgActorRepository::new(pool.clone());
    let follows: Arc<dyn FollowRepository> = Arc::new(PgFollowRepository::new(pool.clone()));
    let needs_approval = || async {
        let target = actors.find_by_id(target_id).await.unwrap().unwrap();
        requires_approval(&follows, &target, follower_id)
            .await
            .unwrap()
    };

    assert!(!needs_approval().await, "承認制でなければ承認は要らない");

    actors
        .update_follow_approval(target_id, Some(true), None)
        .await
        .unwrap();
    follows
        .upsert_pending(target_id, follower_id)
        .await
        .unwrap();
    let settings = actors
        .update_follow_approval(target_id, None, Some(true))
        .await
        .unwrap();
    assert_eq!(
        settings,
        FollowApprovalSettings {
            is_locked: true,
            auto_accept_followed: true
        },
        "省略した項目は変わらない"
    );
    assert!(
        needs_approval().await,
        "本人からの申請が承認待ちの間はフォロー中に数えない"
    );

    follows.accept(target_id, follower_id).await.unwrap();
    assert!(!needs_approval().await);

    actors
        .update_follow_approval(target_id, None, Some(false))
        .await
        .unwrap();
    assert!(
        needs_approval().await,
        "設定 OFF ならフォロー中でも承認が要る"
    );

    cleanup_test_actors(&pool, follower_id, target_id).await;
}
