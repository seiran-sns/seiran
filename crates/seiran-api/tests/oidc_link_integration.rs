//! 外部 OpenID Connect プロバイダ（Google）の紐付け（`user_oidc_links`）と、ユーザーの
//! メールアドレスとの衝突規則の結合テスト。
//!
//! ```sh
//! POSTGRES_USER=seiran_e2e POSTGRES_PASSWORD=seiran_e2e POSTGRES_DB=seiran_e2e DB_PORT=5433 \
//!   cargo test -p seiran-api --test oidc_link_integration -- --ignored
//! ```

mod support;

use seiran_common::repository::oidc::{self, LinkOutcome, PROVIDER_GOOGLE};
use seiran_common::repository::{
    account_claims, AccountCreateError, NewAccount, NewLocalActor, PgUserRepository, UserRepository,
};
use support::{test_db_pool, unique_suffix};

async fn register(
    pool: &sqlx::PgPool,
    email: &str,
    oidc: Option<(&str, &str)>,
) -> Result<i64, AccountCreateError> {
    register_with_actor(pool, email, oidc)
        .await
        .map(|(user_id, _)| user_id)
}

/// `(user_id, actor_id)` を返す版。
async fn register_with_actor(
    pool: &sqlx::PgPool,
    email: &str,
    oidc: Option<(&str, &str)>,
) -> Result<(i64, i64), AccountCreateError> {
    let username = format!("o{}", unique_suffix());
    let actor_id = seiran_common::generate_snowflake_id(chrono::Utc::now());
    let user_id = seiran_common::repository::create_account(
        pool,
        &NewAccount {
            email,
            password_hash: oidc.is_none().then_some("fixture-password-hash"),
            role: "user",
            actor: &NewLocalActor {
                id: actor_id,
                username: &username,
                domain: "localhost",
                at_did: None,
                at_signing_key_pem: None,
                at_rotation_key_pem: None,
                birth_date: None,
            },
            pending_did: None,
            agreed_tos_text: None,
            oidc,
        },
    )
    .await?;
    Ok((user_id, actor_id))
}

fn email(tag: &str) -> String {
    format!("{tag}{}@integration-test.invalid", unique_suffix())
}

fn sub() -> String {
    format!("sub{}", unique_suffix())
}

/// 他のユーザーのメールアドレスと同じ Google アカウントは紐付けられない。自分のものなら紐付けられる。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn link_refuses_email_registered_to_another_user() {
    let pool = test_db_pool().await;
    let a_email = email("a");
    let a = register(&pool, &a_email, None).await.unwrap();
    let b = register(&pool, &email("b"), None).await.unwrap();

    let outcome = oidc::link(&pool, b, PROVIDER_GOOGLE, &sub(), &a_email)
        .await
        .unwrap();
    assert_eq!(outcome, LinkOutcome::EmailTaken);

    let outcome = oidc::link(&pool, a, PROVIDER_GOOGLE, &sub(), &a_email)
        .await
        .unwrap();
    assert_eq!(outcome, LinkOutcome::Linked);
}

/// Gmail の別ドメイン表記と大文字小文字の違いも、同じメールアドレスとして衝突する。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn link_normalizes_gmail_variants() {
    let pool = test_db_pool().await;
    let local = format!("g{}", unique_suffix());
    register(&pool, &format!("{local}@googlemail.com"), None)
        .await
        .unwrap();
    let b = register(&pool, &email("b"), None).await.unwrap();

    let outcome = oidc::link(
        &pool,
        b,
        PROVIDER_GOOGLE,
        &sub(),
        &format!("{}@Gmail.com", local.to_uppercase()),
    )
    .await
    .unwrap();
    assert_eq!(outcome, LinkOutcome::EmailTaken);
}

/// 1つの Google アカウント（`sub`）は1ユーザーにだけ、1ユーザーは1つの Google アカウントにだけ紐付く。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn link_is_one_to_one() {
    let pool = test_db_pool().await;
    let a = register(&pool, &email("a"), None).await.unwrap();
    let b = register(&pool, &email("b"), None).await.unwrap();
    let shared_sub = sub();

    assert_eq!(
        oidc::link(&pool, a, PROVIDER_GOOGLE, &shared_sub, &email("ga"))
            .await
            .unwrap(),
        LinkOutcome::Linked
    );
    assert_eq!(
        oidc::link(&pool, b, PROVIDER_GOOGLE, &shared_sub, &email("gb"))
            .await
            .unwrap(),
        LinkOutcome::SubjectTaken
    );
    assert_eq!(
        oidc::link(&pool, a, PROVIDER_GOOGLE, &sub(), &email("gc"))
            .await
            .unwrap(),
        LinkOutcome::UserAlreadyLinked
    );
    assert!(oidc::unlink(&pool, a, PROVIDER_GOOGLE).await.unwrap());
    assert!(!oidc::unlink(&pool, a, PROVIDER_GOOGLE).await.unwrap());
    assert_eq!(
        oidc::link(&pool, b, PROVIDER_GOOGLE, &shared_sub, &email("gb"))
            .await
            .unwrap(),
        LinkOutcome::Linked
    );
}

/// 紐付け済みの Google アカウントと同じメールアドレスでは、新規登録も他ユーザーのメール変更もできない。
/// 紐付けた本人は、そのメールアドレスへ変更できる。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn linked_google_email_is_reserved() {
    let pool = test_db_pool().await;
    let owner = register(&pool, &email("owner"), None).await.unwrap();
    let other = register(&pool, &email("other"), None).await.unwrap();
    let google_email = email("google");
    assert_eq!(
        oidc::link(&pool, owner, PROVIDER_GOOGLE, &sub(), &google_email)
            .await
            .unwrap(),
        LinkOutcome::Linked
    );

    let err = register(&pool, &google_email, None).await.unwrap_err();
    assert!(matches!(err, AccountCreateError::EmailLinkedToOidc));
    assert!(!account_claims::change_email(&pool, other, &google_email)
        .await
        .unwrap());
    assert!(account_claims::change_email(&pool, owner, &google_email)
        .await
        .unwrap());
}

/// Google で登録したアカウントは、パスワードを持たず、Google アカウントに紐付く。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn register_with_google_links_the_account() {
    let pool = test_db_pool().await;
    let google_email = email("new");
    let subject = sub();
    let user_id = register(&pool, &google_email, Some((PROVIDER_GOOGLE, &subject)))
        .await
        .unwrap();

    let link = oidc::find_by_subject(&pool, PROVIDER_GOOGLE, &subject)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(link.user_id, user_id);
    assert_eq!(link.email, google_email);
    let users = PgUserRepository::new(pool.clone());
    let login = users
        .find_login_by_email(&google_email)
        .await
        .unwrap()
        .unwrap();
    assert!(login.password_hash.is_none());

    // 同じ Google アカウントでもう一度登録はできない。
    let err = register(&pool, &email("again"), Some((PROVIDER_GOOGLE, &subject)))
        .await
        .unwrap_err();
    assert!(matches!(err, AccountCreateError::Db(_)));
}

/// ログイン時のメールアドレス更新は衝突していても通る。その結果、元のユーザーが別のメール
/// アドレスへ変えたあと、元のアドレスには戻れない。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn login_update_may_overlap_and_blocks_returning() {
    let pool = test_db_pool().await;
    let troublesome = email("trouble");
    let a = register(&pool, &troublesome, None).await.unwrap();
    let b = register(&pool, &email("b"), None).await.unwrap();
    let subject = sub();
    assert_eq!(
        oidc::link(&pool, b, PROVIDER_GOOGLE, &subject, &email("before"))
            .await
            .unwrap(),
        LinkOutcome::Linked
    );

    oidc::touch_login(&pool, PROVIDER_GOOGLE, &subject, &troublesome)
        .await
        .unwrap();
    let link = oidc::find_by_subject(&pool, PROVIDER_GOOGLE, &subject)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(link.email, troublesome);

    let elsewhere = email("elsewhere");
    assert!(account_claims::change_email(&pool, a, &elsewhere)
        .await
        .unwrap());
    assert!(!account_claims::change_email(&pool, a, &troublesome)
        .await
        .unwrap());
}

/// 同時に走った「メールアドレス変更」と「Google 紐付け」が、同じアドレスを両方とも取ることはない
/// （SERIALIZABLE の直列化失敗をやり直して、後から来た方が衝突を見る）。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn concurrent_change_email_and_link_never_both_succeed() {
    let pool = test_db_pool().await;
    for _ in 0..20 {
        let changer = register(&pool, &email("changer"), None).await.unwrap();
        let linker = register(&pool, &email("linker"), None).await.unwrap();
        let contested = email("contested");
        let subject = sub();

        let (changed, linked) = tokio::join!(
            account_claims::change_email(&pool, changer, &contested),
            oidc::link(&pool, linker, PROVIDER_GOOGLE, &subject, &contested),
        );
        let changed = changed.unwrap();
        let linked = linked.unwrap() == LinkOutcome::Linked;
        assert!(
            !(changed && linked),
            "変更と紐付けが同じメールアドレスを両方取った"
        );
        assert!(
            changed || linked,
            "どちらも失敗した（やり直しが効いていない）"
        );
    }
}

/// 退会すると紐付けが解かれ、その Google アカウントを別のユーザーが紐付けられる。
/// （退会済みユーザー自身のメールアドレスは退会後も確保されたままなので、Google 側のメール
/// アドレスがそれと別のアカウントで確かめる。）
#[tokio::test]
#[ignore = "実DBが必要"]
async fn withdrawal_releases_google_link() {
    let pool = test_db_pool().await;
    let g_email = email("w");
    let g_sub = sub();
    let (user_id, actor_id) = register_with_actor(&pool, &email("own"), None)
        .await
        .unwrap();
    let outcome = oidc::link(&pool, user_id, PROVIDER_GOOGLE, &g_sub, &g_email)
        .await
        .unwrap();
    assert_eq!(outcome, LinkOutcome::Linked);

    let other = register(&pool, &email("x"), None).await.unwrap();
    let outcome = oidc::link(&pool, other, PROVIDER_GOOGLE, &g_sub, &g_email)
        .await
        .unwrap();
    assert_eq!(outcome, LinkOutcome::SubjectTaken);

    seiran_common::repository::user::withdraw_local_actor(&pool, actor_id, chrono::Utc::now())
        .await
        .unwrap();

    assert!(oidc::find_by_subject(&pool, PROVIDER_GOOGLE, &g_sub)
        .await
        .unwrap()
        .is_none());
    let outcome = oidc::link(&pool, other, PROVIDER_GOOGLE, &g_sub, &g_email)
        .await
        .unwrap();
    assert_eq!(outcome, LinkOutcome::Linked);
}

/// 退会したユーザーのメールアドレスは、ほかのユーザーの登録・メールアドレス変更・Google アカウントの
/// 紐付けと衝突しない。
#[tokio::test]
#[ignore = "実DBが必要"]
async fn withdrawn_users_email_is_reusable() {
    let pool = test_db_pool().await;
    let e = email("r");
    let (_, actor_id) = register_with_actor(&pool, &e, None).await.unwrap();
    seiran_common::repository::user::withdraw_local_actor(&pool, actor_id, chrono::Utc::now())
        .await
        .unwrap();

    let users = PgUserRepository::new(pool.clone());
    assert!(!users.email_exists(&e).await.unwrap());

    // 通常登録で同じメールアドレスを使える。
    let again = register(&pool, &e, None).await.unwrap();
    assert_eq!(users.find_id_by_email(&e).await.unwrap(), Some(again));

    // 別のユーザーは、そのメールアドレスの Google アカウントを紐付けられない（いまは again のもの）。
    let other = register(&pool, &email("o"), None).await.unwrap();
    let outcome = oidc::link(&pool, other, PROVIDER_GOOGLE, &sub(), &e)
        .await
        .unwrap();
    assert_eq!(outcome, LinkOutcome::EmailTaken);
}
