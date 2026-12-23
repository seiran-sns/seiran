//! フォロー作成の実処理（ATPコミット・`follows` INSERT・AP Follow送信・通知等）。
//!
//! `seiran-api::handlers::follows::create_follow`（APIハンドラ）と
//! `jobs::follow_import`（フォローインポートジョブ）の両方から呼ばれる共有ロジック。
//! 元は `create_follow` 内に `&AppState` 依存の3関数として実装されていたが、ジョブは
//! 別構造体 `JobContext` からしか呼ばれないため、`AppState` ではなく [`FollowExecConfig`]
//! （必要なリポジトリ・サービスの束）を明示的に受け取る形に切り出した。
//! API側は `AppState` から都度 `FollowExecConfig` を組み立てて渡す（`AppState::follow_exec_config`）。

use crate::repository::NewNotification;
use std::collections::HashSet;
use std::sync::Arc;

use serde_json::json;
use sqlx::PgPool;

use crate::ap::ApClient;
use crate::atp::fetch_bsky_profile;
use crate::follow_approval::{approve_pending_follow, requires_approval, ApprovalConfig};
use crate::follow_target::{classify_follow_target, FollowTargetKind};
use crate::generate_snowflake_id;
use crate::jetstream_control::touch_jetstream_wanted_dids;
use crate::queue::worker::{priority, FollowExecConfig};
use crate::repository::follow::PendingFollowUpsert;
use crate::repository::NotificationKind;
use crate::repository::{Actor, FediActorProfile, FollowRepository};
use crate::traits::{Job, JobQueue};

#[derive(Debug, Clone)]
pub enum FollowOutcome {
    /// フォローが即座に成立した（ローカル・Bsky）。`already_following` は呼び出し前から
    /// 既にこの関係が存在していたか（`follows` テーブルへの新規INSERTが発生しなかったか）。
    Accepted {
        target_uri: String,
        already_following: bool,
    },
    /// Follow を送信したが相手の Accept 待ち（Fedi）。`already_following` の意味は
    /// `Accepted` と同じ（既にpending/acceptedの関係があった場合に true）。
    Pending {
        target_uri: String,
        already_following: bool,
    },
}

#[derive(Debug)]
pub enum FollowError {
    NotFound(&'static str),
    SelfFollow,
    Blocked,
    /// Fediフォロー経路にローカルユーザーの target_uri を指定した場合のガード（#110対策）
    LocalViaFediGuard,
    BadGateway(String),
    Internal(String),
}

impl std::fmt::Display for FollowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FollowError::NotFound(msg) => write!(f, "{}", msg),
            FollowError::SelfFollow => write!(f, "自分自身はフォローできません"),
            FollowError::Blocked => write!(f, "BLOCKED"),
            FollowError::LocalViaFediGuard => {
                write!(f, "ローカルユーザーはFediフォロー経路で指定できません")
            }
            FollowError::BadGateway(msg) => write!(f, "{}", msg),
            FollowError::Internal(msg) => write!(f, "{}", msg),
        }
    }
}

impl std::error::Error for FollowError {}

/// `target`（ローカルユーザー名 / `@user@domain` / `https://...` / `did:...` / ATPハンドル）
/// を種別判定し、対応する経路でフォロー関係を成立させる。
pub async fn execute_follow(
    target: &str,
    local_actor_id: i64,
    local_username: &str,
    pool: &PgPool,
    ap_client: &Arc<ApClient>,
    queue: &Arc<dyn JobQueue>,
    config: &FollowExecConfig,
) -> Result<FollowOutcome, FollowError> {
    match classify_follow_target(target, &config.local_domain) {
        FollowTargetKind::Local(username) => {
            follow_local(
                &username,
                local_actor_id,
                local_username,
                pool,
                queue,
                config,
            )
            .await
        }
        FollowTargetKind::Bsky(actor_id_or_handle) => {
            follow_bsky(
                &actor_id_or_handle,
                local_actor_id,
                pool,
                ap_client,
                queue,
                config,
            )
            .await
        }
        FollowTargetKind::Fedi(t) => {
            follow_fedi(
                &t,
                local_actor_id,
                local_username,
                pool,
                ap_client,
                queue,
                config,
            )
            .await
        }
    }
}

async fn check_not_blocked(
    config: &FollowExecConfig,
    actor_a: i64,
    actor_b: i64,
) -> Result<(), FollowError> {
    let (is_blocking, is_blocked_by) = config
        .blocks
        .find_relationship(actor_a, actor_b)
        .await
        .map_err(|e| FollowError::Internal(format!("ブロック関係取得失敗: {}", e)))?;
    if is_blocking || is_blocked_by {
        return Err(FollowError::Blocked);
    }
    Ok(())
}

/// ATP follow レコードを伴う accepted フォローを成立させ、新規に成立させた場合は true を返す
/// （既にフォロー関係があれば何もせず false）。
///
/// 先に follows 行を確保（`INSERT ... ON CONFLICT DO NOTHING`）し、確保できたリクエストだけが
/// ATP へコミットする（「ATP コミット → follows INSERT」の順だと、連打・同時実行で ATP follow
/// レコードが2件作られ、片方の rkey がどこにも記録されずアンフォローしても残る）。外部呼び出し（ATP コミット）はトランザクションに
/// 含めず、失敗時は確保した行を削除して元に戻す。
async fn establish_atp_follow(
    config: &FollowExecConfig,
    follower_actor_id: i64,
    target_actor_id: i64,
    target_did: &str,
    log_tag: &str,
) -> Result<bool, FollowError> {
    let claimed = config
        .follows
        .insert_accepted_with_rkey(follower_actor_id, target_actor_id, None)
        .await
        .map_err(|e| FollowError::Internal(format!("[{log_tag}] follows INSERT 失敗: {e}")))?;
    if !claimed {
        return Ok(false);
    }

    let now = chrono::Utc::now();
    let rkey = match config
        .atp_service
        .commit_follow(follower_actor_id, target_did, now)
        .await
    {
        Ok(rkey) => rkey,
        Err(e) => {
            if let Err(del) = config
                .follows
                .delete_by_actors(follower_actor_id, target_actor_id)
                .await
            {
                tracing::error!("[{log_tag}] ATP失敗後の follows 巻き戻し失敗: {del}");
            }
            return Err(FollowError::Internal(format!(
                "[{log_tag}] ATP コミット失敗: {e}"
            )));
        }
    };

    let recorded = config
        .follows
        .set_atp_rkey(follower_actor_id, target_actor_id, &rkey)
        .await
        .map_err(|e| FollowError::Internal(format!("[{log_tag}] atp_rkey 記録失敗: {e}")))?;
    if !recorded {
        // 確保からコミットまでの間にアンフォローされたか、DID 確定後の後追い記録が先に
        // 記録した。こちらが作ったレコードを取り消す。
        if let Err(e) = config
            .atp_service
            .commit_delete_follow(follower_actor_id, &rkey, chrono::Utc::now())
            .await
        {
            tracing::error!("[{log_tag}] 取り残された ATP follow の削除失敗: {e}");
        }
    }
    tracing::info!(
        "[{log_tag}] {} → {} フォロー完了 (rkey={})",
        follower_actor_id,
        target_did,
        rkey
    );
    Ok(true)
}

/// ローカルユーザーへのフォロー（ATP コミット + follows テーブル accepted）
async fn follow_local(
    username: &str,
    local_actor_id: i64,
    local_username: &str,
    pool: &PgPool,
    queue: &Arc<dyn JobQueue>,
    config: &FollowExecConfig,
) -> Result<FollowOutcome, FollowError> {
    let target_actor = config
        .actors
        .find_by_username_domain(username, &config.local_domain)
        .await
        .map_err(|e| FollowError::Internal(format!("[follow/local] ターゲット取得失敗: {}", e)))?
        .ok_or(FollowError::NotFound("ターゲットユーザーが見つかりません"))?;

    if local_actor_id == target_actor.id {
        return Err(FollowError::SelfFollow);
    }

    check_not_blocked(config, local_actor_id, target_actor.id).await?;

    // 承認制（鍵アカウント）のローカルターゲット宛てはpendingのまま留め、ATPコミット自体を
    // 承認されるまで実行しない（`follow_approval::approve_pending_follow`が承認時に行う）。
    // ロック中は「フォローが本当に成立していない」状態を保つのが目的（承認前に相手が
    // フォロワーとしてATP上に見えてしまうのを避ける）。
    let needs_approval = requires_approval(&config.follows, &target_actor, local_actor_id)
        .await
        .map_err(|e| FollowError::Internal(format!("[follow/local] フォロー関係確認失敗: {e}")))?;
    if needs_approval {
        let upsert = config
            .follows
            .upsert_pending(local_actor_id, target_actor.id)
            .await
            .map_err(|e| {
                FollowError::Internal(format!("[follow/local] follows INSERT 失敗: {}", e))
            })?;

        if upsert == PendingFollowUpsert::Inserted {
            let notif_id = generate_snowflake_id(chrono::Utc::now());
            if let Err(e) = config
                .notifications
                .insert(&NewNotification {
                    notifier_actor_id: Some(local_actor_id),
                    ..NewNotification::new(
                        notif_id,
                        target_actor.id,
                        NotificationKind::FollowRequest,
                    )
                })
                .await
            {
                tracing::error!("[follow/local] notifications INSERT 失敗: {}", e);
            }

            config.stream_hub.publish_event(
                HashSet::from([target_actor.id]),
                "followRequest",
                json!({
                    "actor": {
                        "username": local_username,
                        "domain": config.local_domain.as_str(),
                    }
                }),
            );
        }

        tracing::info!(
            "[follow/local] {} → {} フォローリクエスト送信 (pending, 鍵アカウント)",
            local_actor_id,
            target_actor.id
        );

        let target_uri = format!("https://{}/users/{}", config.local_domain, username);
        return Ok(match upsert {
            PendingFollowUpsert::AlreadyAccepted => FollowOutcome::Accepted {
                target_uri,
                already_following: true,
            },
            upsert => FollowOutcome::Pending {
                target_uri,
                already_following: upsert == PendingFollowUpsert::AlreadyPending,
            },
        });
    }

    // 自動承認の対象になる前に出した申請が残っていれば、その申請を承認する（下の INSERT は
    // 既存行を変えないので、pending のまま「フォロー済み」と返してしまう）。
    if target_actor.is_locked
        && approve_existing_request(local_actor_id, &target_actor, pool, queue, config).await?
    {
        return Ok(FollowOutcome::Accepted {
            target_uri: format!("https://{}/users/{}", config.local_domain, username),
            already_following: false,
        });
    }

    let inserted = match local_follow_atp_subject(config, local_actor_id, &target_actor).await? {
        Some(target_did) => {
            establish_atp_follow(
                config,
                local_actor_id,
                target_actor.id,
                &target_did,
                "follow/local",
            )
            .await?
        }
        None => config
            .follows
            .insert_accepted_with_rkey(local_actor_id, target_actor.id, None)
            .await
            .map_err(|e| {
                FollowError::Internal(format!("[follow/local] follows INSERT 失敗: {e}"))
            })?,
    };

    if inserted {
        let notif_id = generate_snowflake_id(chrono::Utc::now());
        if let Err(e) = config
            .notifications
            .insert(&NewNotification {
                notifier_actor_id: Some(local_actor_id),
                ..NewNotification::new(notif_id, target_actor.id, NotificationKind::Follow)
            })
            .await
        {
            tracing::error!("[follow/local] notifications INSERT 失敗: {}", e);
        }

        config.stream_hub.publish_event(
            HashSet::from([target_actor.id]),
            "follow",
            json!({
                "actor": {
                    "username": local_username,
                    "domain": config.local_domain.as_str(),
                }
            }),
        );
    }

    Ok(FollowOutcome::Accepted {
        target_uri: format!("https://{}/users/{}", config.local_domain, username),
        already_following: !inserted,
    })
}

/// `follower_actor_id` から `target` への承認待ちの申請があれば承認し、承認したかを返す。
async fn approve_existing_request(
    follower_actor_id: i64,
    target: &Actor,
    pool: &PgPool,
    queue: &Arc<dyn JobQueue>,
    config: &FollowExecConfig,
) -> Result<bool, FollowError> {
    let status = config
        .follows
        .find_status(follower_actor_id, target.id)
        .await
        .map_err(|e| FollowError::Internal(format!("[follow/local] 申請の確認失敗: {e}")))?;
    if status.as_deref() != Some("pending") {
        return Ok(false);
    }
    let follower = config
        .actors
        .find_by_id(follower_actor_id)
        .await
        .map_err(|e| FollowError::Internal(format!("[follow/local] フォロワー取得失敗: {e}")))?
        .ok_or(FollowError::NotFound("フォロワーが見つかりません"))?;
    let cfg = ApprovalConfig {
        db: pool,
        follows: &config.follows,
        notifications: &config.notifications,
        atp_service: &config.atp_service,
        queue,
        stream_hub: &config.stream_hub,
        local_domain: config.local_domain.as_str(),
    };
    approve_pending_follow(&cfg, &follower, target)
        .await
        .map_err(|e| FollowError::Internal(format!("[follow/local] 自動承認失敗: {e}")))?;
    Ok(true)
}

/// ローカル同士のフォローを ATP に記録するときの相手の DID。どちらかが DID を持たない
/// （シングルホストモード・DNS TXT 登録完了待ち）なら `None` で、フォローは ATP に記録せずに
/// 成立させる。DID が確定したら [`record_missing_local_follows`] が後から記録する。
async fn local_follow_atp_subject(
    config: &FollowExecConfig,
    follower_actor_id: i64,
    target_actor: &crate::repository::Actor,
) -> Result<Option<String>, FollowError> {
    let Some(target_did) = target_actor.at_did.clone() else {
        return Ok(None);
    };
    let follower_has_did = config
        .actors
        .find_by_id(follower_actor_id)
        .await
        .map_err(|e| FollowError::Internal(format!("[follow/local] 実行者取得失敗: {e}")))?
        .is_some_and(|a| a.at_did.is_some());
    Ok(follower_has_did.then_some(target_did))
}

/// ATP に記録されていないローカル同士のフォローを記録する（DID 確定時と起動時）。`actor_id` を
/// 渡すとその人が関わるものだけ。通常のフォローや同じ処理と並行しても、rkey は空のときだけ
/// 書く（`set_atp_rkey`）ので、書けなかった側が自分の作ったレコードを取り消して1件に収まる。
pub async fn record_missing_local_follows(
    pool: &PgPool,
    follows: &dyn FollowRepository,
    atp_service: &crate::atp::AtpCommitService,
    actor_id: Option<i64>,
) {
    let rows =
        match crate::repository::follow::local_follows_missing_atp_record(pool, actor_id).await {
            Ok(rows) => rows,
            Err(e) => {
                tracing::error!("[follow/atp-backfill] 対象取得失敗: {e}");
                return;
            }
        };
    for (follower_id, target_id, target_did) in rows {
        let rkey = match atp_service
            .commit_follow(follower_id, &target_did, chrono::Utc::now())
            .await
        {
            Ok(rkey) => rkey,
            Err(e) => {
                tracing::error!(
                    "[follow/atp-backfill] {follower_id} → {target_id} の ATP コミット失敗: {e}"
                );
                continue;
            }
        };
        let recorded = match follows.set_atp_rkey(follower_id, target_id, &rkey).await {
            Ok(recorded) => recorded,
            Err(e) => {
                tracing::error!("[follow/atp-backfill] atp_rkey 記録失敗: {e}");
                false
            }
        };
        if !recorded {
            if let Err(e) = atp_service
                .commit_delete_follow(follower_id, &rkey, chrono::Utc::now())
                .await
            {
                tracing::error!("[follow/atp-backfill] 取り残された ATP follow の削除失敗: {e}");
            }
        }
    }
}

/// `actor_id_or_handle`（DIDまたはハンドル）をAppViewの`getProfile`で解決し、既存の
/// ローカル/リモートアクター行を探すか、無ければ結婚判定込みで新規upsertする。
/// `follow_bsky`と`link_bsky_follow_with_existing_rkey`（既存DID転入のフォロー復元）の
/// 両方から使う共通ロジック。戻り値: (解決済みactor_id, 解決に使ったDID)。
async fn resolve_bsky_target_actor(
    actor_id_or_handle: &str,
    ap_client: &Arc<ApClient>,
    pool: &PgPool,
    queue: &Arc<dyn JobQueue>,
    config: &FollowExecConfig,
) -> Result<(i64, String), FollowError> {
    let bsky_resp = fetch_bsky_profile(&ap_client.http, actor_id_or_handle)
        .await
        .map_err(|e| {
            tracing::error!("[follow/bsky] AppView 取得失敗: {}", e);
            FollowError::BadGateway("Bsky ユーザーが見つかりません".to_owned())
        })?;
    let did = bsky_resp.did.clone();

    // 自インスタンスのローカルアクター本人が DID 経由で見つかった場合は、AppView 側の
    // ハンドル表記（`user.domain` 形式）で username 列を上書きしてしまわないよう upsert を
    // スキップする（`follows.rs::follow_bsky` と同じ理由）。
    let remote_actor_id = match config.actors.find_by_did(&did).await {
        Ok(Some(existing)) if existing.actor_type == "local" => existing.id,
        _ => {
            crate::seiran_actor_merge::discover_bsky_profile(
                pool,
                queue.as_ref(),
                &(&bsky_resp).into(),
                crate::seiran_actor_merge::DeclarationLookup::Always,
                true,
            )
            .await
            .map_err(|e| {
                FollowError::Internal(format!("[follow/bsky] アクター upsert 失敗: {}", e))
            })?
            .actor_id
        }
    };

    Ok((remote_actor_id, did))
}

/// Bsky リモートユーザーへの ATP フォロー（DID またはハンドル）
async fn follow_bsky(
    actor_id_or_handle: &str,
    local_actor_id: i64,
    pool: &PgPool,
    ap_client: &Arc<ApClient>,
    queue: &Arc<dyn JobQueue>,
    config: &FollowExecConfig,
) -> Result<FollowOutcome, FollowError> {
    let (remote_actor_id, did) =
        resolve_bsky_target_actor(actor_id_or_handle, ap_client, pool, queue, config).await?;

    check_not_blocked(config, local_actor_id, remote_actor_id).await?;

    let inserted =
        establish_atp_follow(config, local_actor_id, remote_actor_id, &did, "follow/bsky").await?;

    touch_jetstream_wanted_dids(pool).await;

    if let Err(e) = queue
        .enqueue(
            Job::ActorHistorySync {
                ap_uri: None,
                at_did: Some(did.clone()),
            },
            priority::LOW,
        )
        .await
    {
        tracing::error!("[follow/bsky] ActorHistorySync enqueue 失敗: {}", e);
    }

    Ok(FollowOutcome::Accepted {
        target_uri: format!("at://{}", did),
        already_following: !inserted,
    })
}

/// 既存DID転入フロー（`docs/account_migration.md`）専用: 転入取り込みで既に
/// `commit_generic_record`によりATPリポジトリへ複製済みの`app.bsky.graph.follow`
/// レコード（`existing_rkey`）について、`follows`テーブルへの反映のみを行う。
/// `follow_bsky`と異なりATPへの新規コミットは**行わない**（同じフォロー関係を
/// 元のrkeyと新しいrkeyで二重にリポジトリへ書き込んでしまうのを避けるため）。
pub async fn link_bsky_follow_with_existing_rkey(
    target_did: &str,
    local_actor_id: i64,
    existing_rkey: &str,
    pool: &PgPool,
    ap_client: &Arc<ApClient>,
    queue: &Arc<dyn JobQueue>,
    config: &FollowExecConfig,
) -> Result<FollowOutcome, FollowError> {
    let (remote_actor_id, did) =
        resolve_bsky_target_actor(target_did, ap_client, pool, queue, config).await?;

    check_not_blocked(config, local_actor_id, remote_actor_id).await?;

    let inserted = config
        .follows
        .insert_accepted_bsky(local_actor_id, remote_actor_id, existing_rkey)
        .await
        .map_err(|e| {
            FollowError::Internal(format!("[migration/follow] follows INSERT 失敗: {}", e))
        })?;

    tracing::info!(
        "[migration/follow] {} → {} フォロー復元完了 (rkey={})",
        local_actor_id,
        did,
        existing_rkey
    );

    touch_jetstream_wanted_dids(pool).await;

    if let Err(e) = queue
        .enqueue(
            Job::ActorHistorySync {
                ap_uri: None,
                at_did: Some(did.clone()),
            },
            priority::LOW,
        )
        .await
    {
        tracing::error!("[migration/follow] ActorHistorySync enqueue 失敗: {}", e);
    }

    Ok(FollowOutcome::Accepted {
        target_uri: format!("at://{}", did),
        already_following: !inserted,
    })
}

/// Fedi リモートユーザーへの AP フォロー
async fn follow_fedi(
    target: &str,
    local_actor_id: i64,
    local_username: &str,
    pool: &PgPool,
    ap_client: &Arc<ApClient>,
    queue: &Arc<dyn JobQueue>,
    config: &FollowExecConfig,
) -> Result<FollowOutcome, FollowError> {
    let target_uri = resolve_target_uri(ap_client, target).await.map_err(|e| {
        tracing::error!("[follow/fedi] ターゲット解決失敗: {}", e);
        FollowError::Internal(format!("ターゲット解決失敗: {}", e))
    })?;

    // target_uri が自ドメインを指す場合、fetch_actor/discover_fedi_profile へ進まず拒否する
    // （ローカルユーザーを fedi フォロー経路で解決させると影の重複 fedi 行が生成される、#110）。
    if crate::ap::extract_local_username(&target_uri, &config.local_domain).is_some() {
        return Err(FollowError::LocalViaFediGuard);
    }

    let signing_key =
        crate::system_actor::system_signing_key(&config.local_domain, &config.ap_private_key_pem);
    let remote_ap = ap_client
        .fetch_actor_signed(&target_uri, (&signing_key.0, &signing_key.1))
        .await
        .map_err(|e| FollowError::BadGateway(format!("リモートアクター取得失敗: {}", e)))?;

    let profile = FediActorProfile::from_ap_actor(&remote_ap, &target_uri, None)
        .map_err(|e| FollowError::BadGateway(e.to_string()))?;
    let remote_inbox = profile.ap_inbox_url.clone();

    let now = chrono::Utc::now();
    let outcome =
        crate::seiran_actor_merge::discover_fedi_profile(pool, queue.as_ref(), &profile, true)
            .await
            .map_err(|e| {
                FollowError::Internal(format!("[follow/fedi] リモートアクター upsert 失敗: {}", e))
            })?;
    let remote_actor_id = outcome.actor_id;

    check_not_blocked(config, local_actor_id, remote_actor_id).await?;

    // 本家Misskey準拠: 相手が鍵アカウント（manuallyApprovesFollowers）でなければ、
    // Follow送信と同時にDB上は即座にacceptedとして確定する（相手サーバーのAccept返信を
    // 待たない楽観的確定）。pendingのまま留まると、Aria側は
    // フォロー操作後に一度だけ（1秒後）再取得してボタン状態を更新する設計のため、Accept受信
    // まで「処理中」表示に固まって見える（実際のフォロー成立自体は待たずに反映すべき）。
    // 鍵アカウント宛はpendingのままAccept受信を待つ。
    let is_locked = remote_ap.manually_approves_followers;
    // (新規に関係を作ったか, Accept待ち(pending)のままか)
    let (inserted, is_pending) = if is_locked {
        let upsert = config
            .follows
            .upsert_pending(local_actor_id, remote_actor_id)
            .await
            .map_err(|e| {
                FollowError::Internal(format!("[follow/fedi] follows INSERT 失敗: {}", e))
            })?;
        (
            upsert == PendingFollowUpsert::Inserted,
            upsert != PendingFollowUpsert::AlreadyAccepted,
        )
    } else {
        // リモートseiranアクター（#236で結婚成立済み、真正なat_did）宛てで、かつ相手が
        // 非承認制なら、Follow送信と同時にATP側`commit_follow`も実行する（#238）。
        // 承認制の場合は`jobs::inbound_activity_process::follow::handle_accept`が
        // Accept受信時に同じことを行う（フォロー承認制はAPにしかない概念のため、
        // ATPコミット自体を「本当に成立」するまで遅らせる設計）。`outcome.married`は
        // 今回の呼び出しで新たに結婚した場合のみ真になるため、既に結婚済みの相手への
        // 再フォローも含めて拾えるよう、行の現在の`actor_type`を確認し直す。
        let married_actor = config
            .actors
            .find_by_id(remote_actor_id)
            .await
            .ok()
            .flatten()
            .filter(|a| a.actor_type == "remote_seiran");
        let atp_rkey = match married_actor.and_then(|a| a.at_did) {
            Some(did) => match config
                .atp_service
                .commit_follow(local_actor_id, &did, now)
                .await
            {
                Ok(rkey) => Some(rkey),
                Err(e) => {
                    tracing::error!(
                        "[follow/fedi] ATP follow commit失敗（AP側のフォローは継続）: {}",
                        e
                    );
                    None
                }
            },
            None => None,
        };
        config
            .follows
            .insert_accepted_with_rkey(local_actor_id, remote_actor_id, atp_rkey.as_deref())
            .await
            .map_err(|e| {
                FollowError::Internal(format!("[follow/fedi] follows INSERT 失敗: {}", e))
            })?;
        if atp_rkey.is_some() {
            touch_jetstream_wanted_dids(pool).await;
        }
        (true, false)
    };

    let local_actor_uri = format!("https://{}/users/{}", config.local_domain, local_username);
    let actor_key_id = format!("{}#main-key", local_actor_uri);
    let follow_id = format!(
        "https://{}/activities/follow/{}-{}",
        config.local_domain, local_actor_id, remote_actor_id
    );

    let follow_activity = json!({
        "@context": "https://www.w3.org/ns/activitystreams",
        "type": "Follow",
        "id": follow_id,
        "actor": local_actor_uri,
        "object": target_uri
    });

    let body = serde_json::to_string(&follow_activity).map_err(|e| {
        FollowError::Internal(format!("[follow/fedi] JSON シリアライズ失敗: {}", e))
    })?;

    ap_client
        .sign_and_post(
            &remote_inbox,
            &body,
            &actor_key_id,
            &config.ap_private_key_pem,
        )
        .await
        .map_err(|e| {
            tracing::error!("[follow/fedi] Follow 送信失敗: {}", e);
            FollowError::BadGateway(format!("Follow 送信失敗: {}", e))
        })?;

    if is_pending {
        tracing::info!(
            "[follow/fedi] {} → {} Follow 送信完了 (pending, 鍵アカウント)",
            local_actor_uri,
            target_uri
        );
        Ok(FollowOutcome::Pending {
            target_uri,
            already_following: !inserted,
        })
    } else {
        tracing::info!(
            "[follow/fedi] {} → {} Follow 送信完了 (accepted, 楽観的確定)",
            local_actor_uri,
            target_uri
        );
        Ok(FollowOutcome::Accepted {
            target_uri,
            already_following: !inserted,
        })
    }
}

/// `@alice@mastodon.social` または `https://...` 形式のターゲットを Actor URI に解決する
async fn resolve_target_uri(
    ap_client: &Arc<ApClient>,
    target: &str,
) -> Result<String, crate::ApError> {
    let t = target.trim().trim_start_matches('@');

    if t.starts_with("https://") || t.starts_with("http://") {
        return Ok(t.to_string());
    }

    let parts: Vec<&str> = t.splitn(2, '@').collect();
    if parts.len() == 2 {
        return ap_client.resolve_webfinger(parts[0], parts[1]).await;
    }

    Err(crate::ApError::Other(format!(
        "ターゲット形式が不正です: {}",
        target
    )))
}
