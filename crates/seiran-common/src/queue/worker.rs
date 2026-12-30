//! WorkerEngine: ジョブのデキュー・実行・リトライを管理する実行エンジン
//!
//! # 動作フロー
//! 1. `JobQueue::dequeue_blocking` で実行可能なジョブを待機・取得（バックエンド非依存）
//! 2. グローバル並列数セマフォの permit を取得してから別タスクで実行
//! 3. 対応するジョブハンドラを呼び出し
//! 4. 失敗時は `JobQueue::enqueue_retry` で指数バックオフ後の再投入をキューに委ねる
//!    （リトライ待ち状態はキュー側が保持する。Redis 実装ならプロセス再起動を跨いで残る）
//!
//! # 優先度定数
//! ```
//! const PRIORITY_CRITICAL : i32 = 100;  // ATP リポジトリコミット
//! const PRIORITY_HIGH     : i32 =  50;  // AP 配送（アウトバウンド）
//! const PRIORITY_NORMAL   : i32 =  10;  // インバウンド処理、メタデータ解決
//! const PRIORITY_LOW      : i32 =   1;  // 過去ログ同期
//! ```

use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::ap::ApClient;
use crate::atp::AtpCommitService;
use crate::jobs;
use crate::oembed_whitelist::OembedWhitelist;
use crate::repository::{
    ActorRepository, BlockRepository, FollowRepository, HashtagRepository, ListRepository,
    NotificationRepository, PgSiteSettingsRepository, PostRepository, ReactionRepository,
    RemoteEmojiRepository,
};
use crate::streaming::StreamHub;
use crate::traits::{Job, JobError, JobQueue, QueuedJob};
use crate::LocalDomain;

/// ジョブの優先度定数
pub mod priority {
    pub const CRITICAL: i32 = 100;
    pub const HIGH: i32 = 50;
    pub const NORMAL: i32 = 10;
    pub const LOW: i32 = 1;
}

/// WorkerEngine が同時実行するジョブ数のデフォルト上限。
/// キューに大量のジョブが溜まっていた状態から復帰した際、一斉に spawn して
/// リソースを食い潰す（サンダリングハード）のを防ぐ。
/// `db::recommended_max_connections` がDBプールサイズの見積もりにも使うため`pub`。
pub const DEFAULT_MAX_CONCURRENT_JOBS: usize = 32;

/// リトライ設定
struct RetryConfig {
    max_attempts: u32,
    /// 初回待機時間（この値を底として指数バックオフ）
    base_delay_ms: u64,
    /// 最大待機時間（上限キャップ）
    max_delay_ms: u64,
}

/// AP 配送ジョブ（`Job::ApDelivery`）に必要な設定。
/// 起動時に `seiran-server` が secrets / 環境変数から一度だけ組み立てて注入する。
#[derive(Clone)]
pub struct DeliveryConfig {
    pub local_domain: crate::LocalDomain,
    pub ap_private_key_pem: Option<String>,
    pub ap_public_key_pem: Option<String>,
}

/// フォロー実行ジョブ（`Job::FollowImportProcess`）に必要な設定。`seiran-api` の
/// `AppState` が持つフォロー実行に必要なリポジトリ群・サービスを、ハンドラ専用の
/// `AppState` に依存せず `JobContext` からも使えるようにするための設定の束。
/// `follow_exec::execute_follow` に渡す（`docs/architecture.md` 参照）。
#[derive(Clone)]
pub struct FollowExecConfig {
    pub actors: Arc<dyn ActorRepository>,
    pub follows: Arc<dyn FollowRepository>,
    pub blocks: Arc<dyn BlockRepository>,
    pub notifications: Arc<dyn NotificationRepository>,
    pub atp_service: Arc<AtpCommitService>,
    pub stream_hub: Arc<StreamHub>,
    pub local_domain: LocalDomain,
    pub ap_private_key_pem: String,
}

/// インバウンド AP アクティビティ処理ジョブ（`Job::InboundActivityProcess`）に必要な設定。
/// `federation-inbox` ロールが起動時に一度だけ組み立てて注入する
/// （`all` ロールでは埋め込み Worker が api/federation と同じ `stream_hub` を共有する）。
#[derive(Clone)]
pub struct InboxContext {
    pub db_pool: PgPool,
    pub actor_repo: Arc<dyn ActorRepository>,
    pub follow_repo: Arc<dyn FollowRepository>,
    /// Block受信時のフォロー拒否判定・ブロック済みチェックに使う。
    pub block_repo: Arc<dyn BlockRepository>,
    pub post_repo: Arc<dyn PostRepository>,
    pub reaction_repo: Arc<dyn ReactionRepository>,
    /// 通知（フォロー・リアクション等）の永続化リポジトリ。
    pub notification_repo: Arc<dyn NotificationRepository>,
    /// ハッシュタグ抽出・リンク（AP受信投稿のハッシュタグ永続化）。
    pub hashtag_repo: Arc<dyn HashtagRepository>,
    /// AP受信で見つけたリモートカスタム絵文字のカタログ記録（#73）。
    pub remote_emoji_repo: Arc<dyn RemoteEmojiRepository>,
    /// リアルタイム配信のuserListチャンネル判定（`ChannelScope::list_ids`構築）に使う。
    pub list_repo: Arc<dyn ListRepository>,
    pub local_domain: crate::LocalDomain,
    pub ap_private_key_pem: String,
    /// リアルタイム更新（#37）の共有ストリーミングハブ。standalone Worker では
    /// 接続クライアントの居ない空ハブになる（`Role::Firehose` と同じ扱い）。
    pub stream_hub: Arc<StreamHub>,
    /// `note_save::save_ap_note_core`からのOGPリンクカード等enqueue用。`JobContext.queue`と
    /// 必ず同一インスタンスを渡すこと（`InMemoryJobQueue`はプロセス内メモリのみで完結するため、
    /// 別インスタンスだとenqueueした側とdequeueする側が食い違い、ジョブがサイレントに失われる）。
    pub queue: Arc<dyn JobQueue>,
    /// リモートseiranアクターへの能動フォローがAcceptされた時点でのATP側`commit_follow`
    /// （#238）に使う。
    pub atp_service: Arc<crate::atp::service::AtpCommitService>,
}

/// ジョブ実行コンテキスト（ハンドラに渡す）
pub struct JobContext {
    pub queue: Arc<dyn JobQueue>,
    /// ドメイン単位の同時実行制限（ActorHistorySync 等で使用）
    pub domain_semaphores: Arc<tokio::sync::Mutex<HashMap<String, Arc<Semaphore>>>>,
    /// アクター単位の排他実行制御（AtpRepositoryPublish 等で使用）
    pub actor_semaphores: Arc<tokio::sync::Mutex<HashMap<i64, Arc<Semaphore>>>>,
    /// DB 接続プール（フェーズ4以降のジョブハンドラが使用）
    pub db_pool: Option<sqlx::PgPool>,
    /// AP クライアント（HTTP クライアントと公開鍵キャッシュを保持）
    pub ap_client: Arc<ApClient>,
    /// AP 配送設定（ApDelivery ジョブが使用）
    pub delivery: Option<DeliveryConfig>,
    /// インバウンド AP アクティビティ処理設定（InboundActivityProcess ジョブが使用）
    pub inbox: Option<InboxContext>,
    /// oEmbed embed機能の許可ドメイン判定（OgpFetch・LinkCardEmbedResolve ジョブが使用）
    pub oembed_whitelist: Option<Arc<crate::oembed_whitelist::OembedWhitelist>>,
    /// フォロー実行ジョブ（`Job::FollowImportProcess`）が使用
    pub follow_exec: Option<FollowExecConfig>,
    /// ATP コミット（`Job::BskyPostCommitDeferred`・`Job::AccountWithdrawUnfollowAll`）に使う。
    /// api と同じインスタンスを渡し、コミットを subscribeRepos の接続へ流す。
    pub atp_service: Option<Arc<AtpCommitService>>,
    /// DB内機密フィールド（`storage_providers.secret_key`等）のAES-256-GCM復号鍵。
    /// 既存DID転入フロー（`Job::MigrationImportProcess`）がblob保存先ストレージ
    /// プロバイダーを選択する際に使用（`Secrets::encryption_key_bytes`と同じ値）。
    pub encryption_key: Option<Vec<u8>>,
}

impl JobContext {
    /// `ap_client` は呼び出し元（`seiran-server`）が起動時に一度だけ生成した共有インスタンスを
    /// 受け取る。ここでローカルに `reqwest::Client` を生成すると、api/federation ロールと
    /// 別のコネクションプールになってしまうため禁止（`docs/coding_rules.md` 禁止事項 #8）。
    pub fn new(queue: Arc<dyn JobQueue>, ap_client: Arc<ApClient>) -> Self {
        Self {
            queue,
            domain_semaphores: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            actor_semaphores: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            db_pool: None,
            ap_client,
            delivery: None,
            inbox: None,
            oembed_whitelist: None,
            follow_exec: None,
            atp_service: None,
            encryption_key: None,
        }
    }

    pub fn with_db_pool(mut self, pool: sqlx::PgPool) -> Self {
        self.db_pool = Some(pool);
        self
    }

    pub fn with_oembed_whitelist(
        mut self,
        whitelist: Arc<crate::oembed_whitelist::OembedWhitelist>,
    ) -> Self {
        self.oembed_whitelist = Some(whitelist);
        self
    }

    pub fn with_delivery_config(mut self, config: DeliveryConfig) -> Self {
        self.delivery = Some(config);
        self
    }

    pub fn with_inbox_context(mut self, inbox: InboxContext) -> Self {
        self.inbox = Some(inbox);
        self
    }

    pub fn with_follow_exec_config(mut self, follow_exec: FollowExecConfig) -> Self {
        self.follow_exec = Some(follow_exec);
        self
    }

    pub fn with_atp_service(mut self, atp_service: Arc<AtpCommitService>) -> Self {
        self.atp_service = Some(atp_service);
        self
    }

    pub fn with_encryption_key(mut self, encryption_key: Vec<u8>) -> Self {
        self.encryption_key = Some(encryption_key);
        self
    }

    /// ドメイン単位のセマフォを取得または生成します（最大並列数: 2）
    pub async fn get_domain_semaphore(&self, domain: &str) -> Arc<Semaphore> {
        let mut map = self.domain_semaphores.lock().await;
        map.entry(domain.to_string())
            .or_insert_with(|| Arc::new(Semaphore::new(2)))
            .clone()
    }

    /// アクター単位の排他セマフォ（最大並列数: 1）を取得または生成します
    pub async fn get_actor_semaphore(&self, actor_id: i64) -> Arc<Semaphore> {
        let mut map = self.actor_semaphores.lock().await;
        map.entry(actor_id)
            .or_insert_with(|| Arc::new(Semaphore::new(1)))
            .clone()
    }

    /// list-relayプロキシアクターの署名鍵（キーID, 秘密鍵PEM）を`inbox`/`delivery`いずれか
    /// 設定済みの方から組み立てる。Authorized Fetch（secure mode）対応のGET
    /// （`ApClient::fetch_actor_signed`/`fetch_ap_collection_uris`）に使う。
    /// どちらも未設定（`ap_private_key_pem`欠落を含む）ならNoneを返し、呼び出し側は
    /// 未署名フェッチにフォールバックする。
    pub fn system_signing_key(&self) -> Option<(String, String)> {
        let local_and_pem = self
            .inbox
            .as_ref()
            .map(|i| (i.local_domain.clone(), i.ap_private_key_pem.clone()))
            .or_else(|| {
                self.delivery.as_ref().and_then(|d| {
                    d.ap_private_key_pem
                        .clone()
                        .map(|pem| (d.local_domain.clone(), pem))
                })
            })?;
        Some(crate::system_actor::system_signing_key(
            &local_and_pem.0,
            &local_and_pem.1,
        ))
    }
}

/// WorkerEngine: ジョブキューを監視し、ジョブを実行するバックグラウンドエンジン。
/// `queue` は `JobQueue` トレイトオブジェクトのため、InMemory / Redis どちらの
/// バックエンドでも同一コードで動作する。
pub struct WorkerEngine {
    queue: Arc<dyn JobQueue>,
    ctx: Arc<JobContext>,
    max_concurrent: usize,
}

impl WorkerEngine {
    pub fn new(queue: Arc<dyn JobQueue>, ap_client: Arc<ApClient>) -> Self {
        let ctx = Arc::new(JobContext::new(queue.clone(), ap_client));
        Self {
            queue,
            ctx,
            max_concurrent: DEFAULT_MAX_CONCURRENT_JOBS,
        }
    }

    pub fn new_with_db(config: WorkerConfig) -> Self {
        let WorkerConfig {
            queue,
            pool,
            ap_client,
            delivery,
            inbox,
            follow_exec,
            atp_service,
            encryption_key,
        } = config;
        let oembed_whitelist = Arc::new(OembedWhitelist::new(Arc::new(
            PgSiteSettingsRepository::new(pool.clone()),
        )));
        let mut ctx_builder = JobContext::new(queue.clone(), ap_client)
            .with_db_pool(pool)
            .with_delivery_config(delivery)
            .with_oembed_whitelist(oembed_whitelist)
            .with_atp_service(atp_service)
            .with_encryption_key(encryption_key);
        if let Some(inbox) = inbox {
            ctx_builder = ctx_builder.with_inbox_context(inbox);
        }
        if let Some(follow_exec) = follow_exec {
            ctx_builder = ctx_builder.with_follow_exec_config(follow_exec);
        }
        let ctx = Arc::new(ctx_builder);
        Self {
            queue,
            ctx,
            max_concurrent: DEFAULT_MAX_CONCURRENT_JOBS,
        }
    }

    /// 同時実行数の上限を変更する（既定は `DEFAULT_MAX_CONCURRENT_JOBS`）。
    pub fn with_max_concurrent(mut self, max_concurrent: usize) -> Self {
        self.max_concurrent = max_concurrent.max(1);
        self
    }

    /// `shutdown` が発火するまでジョブを取り出して実行し続ける。発火したら取り出しを止め、
    /// 実行中のジョブが終わるのを（最長 `DRAIN_TIMEOUT`）待ってから戻る。
    /// 取り出していないジョブはキューに残る（Redis なら次に起動したプロセスが処理する）。
    pub async fn run(self, shutdown: CancellationToken) {
        tracing::info!(
            "[WorkerEngine] ジョブワーカー起動 (最大並列数: {})",
            self.max_concurrent
        );
        let semaphore = Arc::new(Semaphore::new(self.max_concurrent));

        loop {
            // 空きを確保してから取り出す。先に取り出すと、満杯の間に停止したとき
            // 取り出したジョブを実行できないまま抱えることになる。
            let permit = tokio::select! {
                _ = shutdown.cancelled() => break,
                permit = Arc::clone(&semaphore).acquire_owned() => {
                    permit.expect("semaphore は閉じられない")
                }
            };
            let Some(queued) = self.queue.dequeue(&shutdown).await else {
                break;
            };
            let ctx = self.ctx.clone();
            let queue = self.queue.clone();
            tokio::spawn(async move {
                execute_with_retry(queued, ctx, queue).await;
                drop(permit);
            });
        }

        tracing::info!("[WorkerEngine] 取り出しを止めました。実行中のジョブの完了を待ちます。");
        let all = u32::try_from(self.max_concurrent).unwrap_or(u32::MAX);
        let drained = tokio::time::timeout(DRAIN_TIMEOUT, semaphore.acquire_many(all)).await;
        match drained {
            Ok(_) => tracing::info!("[WorkerEngine] 実行中のジョブがすべて終わりました。"),
            Err(_) => tracing::warn!(
                "[WorkerEngine] {}秒以内に終わらなかったジョブを打ち切ります。",
                DRAIN_TIMEOUT.as_secs()
            ),
        }
    }
}

/// `WorkerEngine::new_with_db` に渡す、ジョブの実行に必要な共有インスタンス一式。
pub struct WorkerConfig {
    pub queue: Arc<dyn JobQueue>,
    pub pool: PgPool,
    /// 呼び出し元（`seiran-server`）が起動時に一度だけ生成した共有インスタンス。
    pub ap_client: Arc<ApClient>,
    pub delivery: DeliveryConfig,
    pub inbox: Option<InboxContext>,
    pub follow_exec: Option<FollowExecConfig>,
    pub atp_service: Arc<AtpCommitService>,
    pub encryption_key: Vec<u8>,
}

/// 停止時に実行中のジョブを待つ上限。コンテナの停止猶予（`stop_grace_period`）より短くする。
const DRAIN_TIMEOUT: Duration = Duration::from_secs(60);

/// ジョブを実行し、失敗時は指数バックオフでリトライキューへ再投入します。
async fn execute_with_retry(queued: QueuedJob, ctx: Arc<JobContext>, queue: Arc<dyn JobQueue>) {
    let QueuedJob {
        job,
        priority,
        attempt,
    } = queued;
    let config = retry_config_for(&job);
    let job_name = job_name(&job);

    tracing::info!(
        "[Worker] 実行開始: {} (attempt {}/{})",
        job_name,
        attempt + 1,
        config.max_attempts
    );

    // 所有権をクローンして渡すことで、ライフタイム参照による非Send問題を解消
    let result = dispatch_job(job.clone(), ctx.clone()).await;

    match result {
        Ok(()) => {
            tracing::info!("[Worker] 完了: {}", job_name);
        }
        // 恒久的失敗（不正な入力・署名鍵未設定等）はリトライしても結果が変わらないため、
        // 残り試行回数に関わらず即座に諦める。
        Err(e) if e.is_permanent() => {
            tracing::error!(
                "[Worker] 恒久的失敗のため破棄（リトライしない）: {} - {}",
                job_name,
                e
            );
        }
        Err(e) if attempt + 1 < config.max_attempts => {
            // 指数バックオフ + ジッター（0〜1秒）
            let jitter_ms = {
                use argon2::password_hash::rand_core::{OsRng, RngCore};
                let mut rng = OsRng;
                rng.next_u32() as u64 % 1000
            };
            let wait = Duration::from_millis(backoff_delay_ms(&config, attempt) + jitter_ms);

            tracing::error!(
                "[Worker] 失敗: {} - {} → {}ms後にリトライ (attempt {})",
                job_name,
                e,
                wait.as_millis(),
                attempt + 1
            );

            if let Err(enqueue_err) = queue.enqueue_retry(job, priority, attempt + 1, wait).await {
                tracing::error!(
                    "[Worker] リトライ再投入失敗（ジョブは失われました）: {} - {}",
                    job_name,
                    enqueue_err
                );
            }
        }
        Err(e) => {
            tracing::error!(
                "[Worker] 最大リトライ数に達しました（破棄）: {} - {}",
                job_name,
                e
            );
        }
    }
}

/// 指数バックオフの待機時間（ジッター抜き）を計算する。
/// `base_delay_ms * 2^attempt` を `max_delay_ms` でクランプする。
fn backoff_delay_ms(config: &RetryConfig, attempt: u32) -> u64 {
    config
        .base_delay_ms
        .saturating_mul(1u64.checked_shl(attempt).unwrap_or(u64::MAX))
        .min(config.max_delay_ms)
}

/// ジョブ種別ごとにハンドラを呼び出します（所有権を受け取る）
async fn dispatch_job(job: Job, ctx: Arc<JobContext>) -> Result<(), JobError> {
    match job {
        Job::ActorHistorySync { ap_uri, at_did } => {
            jobs::actor_history_sync::handle(ap_uri, at_did, ctx)
                .await
                .map_err(JobError::from)
        }
        // AP配送は ApError の種類（署名鍵未設定・不正なJSON応答等）から恒久/一時を判別できるため、
        // JobError をネイティブに返す（`ap/client.rs` の `From<ApError> for JobError` 参照）。
        Job::ApDelivery { actor_id, kind } => jobs::ap_delivery::handle(actor_id, kind, ctx).await,
        Job::InboundActivityProcess { raw_activity } => {
            jobs::inbound_activity_process::handle(raw_activity, ctx)
                .await
                .map_err(JobError::from)
        }
        Job::ActorMetadataResolve { actor_id } => {
            jobs::actor_metadata_resolve::handle(actor_id, ctx)
                .await
                .map_err(JobError::from)
        }
        Job::AtpRepositoryPublish {
            actor_id,
            commit_type,
        } => jobs::atp_repository_publish::handle(actor_id, commit_type, ctx)
            .await
            .map_err(JobError::from),
        Job::BskyVideoPoll { media_file_id } => jobs::bsky_video_poll::handle(media_file_id, ctx)
            .await
            .map_err(JobError::from),
        Job::BskyImageVariant {
            media_file_id,
            kind,
        } => jobs::bsky_image_variant::handle(media_file_id, kind, ctx)
            .await
            .map_err(JobError::from),
        Job::ProxyFollowSync {
            target_actor_id,
            want_follow,
        } => jobs::proxy_follow_sync::handle(target_actor_id, want_follow, ctx)
            .await
            .map_err(JobError::from),
        Job::AccountWithdrawUnfollowAll { actor_id, username } => {
            jobs::account_withdraw_unfollow_all::handle(actor_id, username, ctx)
                .await
                .map_err(JobError::from)
        }
        Job::FollowRequestsBulkAccept { actor_id } => {
            jobs::follow_requests_bulk_accept::handle(actor_id, ctx)
                .await
                .map_err(JobError::from)
        }
        Job::BskyPostCommitDeferred {
            actor_id,
            post_id,
            pending_media_file_id,
        } => jobs::bsky_post_commit_deferred::handle(actor_id, post_id, pending_media_file_id, ctx)
            .await
            .map_err(JobError::from),
        Job::BskyDmSend { post_id } => jobs::bsky_dm_send::handle(post_id, ctx)
            .await
            .map_err(JobError::from),
        Job::BskyDmReactionAdd {
            post_id,
            actor_id,
            content,
        } => jobs::bsky_dm_reaction::handle_add(post_id, actor_id, content, ctx)
            .await
            .map_err(JobError::from),
        Job::BskyDmReactionRemove {
            post_id,
            actor_id,
            content,
        } => jobs::bsky_dm_reaction::handle_remove(post_id, actor_id, content, ctx)
            .await
            .map_err(JobError::from),
        Job::BskyDmHide { post_id, actor_id } => {
            jobs::bsky_dm_reaction::handle_hide(post_id, actor_id, ctx)
                .await
                .map_err(JobError::from)
        }
        Job::RemoteFollowListSync {
            actor_id,
            direction,
        } => jobs::remote_follow_list_sync::handle(actor_id, direction, ctx)
            .await
            .map_err(JobError::from),
        Job::RemoteActorResolve { uri } => jobs::remote_actor_resolve::handle(uri, ctx)
            .await
            .map_err(JobError::from),
        Job::LinkResolve { url } => jobs::link_resolve::handle(url, ctx)
            .await
            .map_err(JobError::from),
        Job::DmRecipientResolve { post_id, uri } => {
            jobs::dm_recipient_resolve::handle(post_id, uri, ctx)
                .await
                .map_err(JobError::from)
        }
        Job::RemoteFeaturedSync { actor_id } => jobs::remote_featured_sync::handle(actor_id, ctx)
            .await
            .map_err(JobError::from),
        Job::RemoteProfileRefresh { actor_id } => {
            jobs::remote_profile_refresh::handle(actor_id, ctx)
                .await
                .map_err(JobError::from)
        }
        Job::AlsoKnownAsVerify {
            owner_actor_id,
            target_actor_id,
        } => jobs::also_known_as_verify::handle(owner_actor_id, target_actor_id, ctx)
            .await
            .map_err(JobError::from),
        Job::RemoteAlsoKnownAsSync { owner_actor_id } => {
            jobs::also_known_as_sync::handle(owner_actor_id, ctx)
                .await
                .map_err(JobError::from)
        }
        Job::RelayFollowSync {
            relay_id,
            want_follow,
        } => jobs::relay_follow_sync::handle(relay_id, want_follow, ctx)
            .await
            .map_err(JobError::from),
        Job::OgpFetch {
            post_id,
            url,
            position,
        } => jobs::ogp_fetch::handle(post_id, url, position, ctx)
            .await
            .map_err(JobError::from),
        Job::LinkCardEmbedResolve {
            post_id,
            position,
            url,
        } => jobs::link_card_embed_resolve::handle(post_id, position, url, ctx)
            .await
            .map_err(JobError::from),
        Job::BskyGatesFetch {
            post_id,
            author_did,
            at_uri,
        } => jobs::bsky_gates_fetch::handle(post_id, author_did, at_uri, ctx)
            .await
            .map_err(JobError::from),
        Job::BskyPostEditApply { at_uri, cid } => {
            jobs::bsky_post_edit_apply::handle(at_uri, cid, ctx)
                .await
                .map_err(JobError::from)
        }
        Job::BskyNotificationProcess {
            author_did,
            at_uri,
            cid,
            record,
            silent,
        } => jobs::bsky_notification_process::handle(
            jobs::bsky_notification_process::Notified {
                author_did,
                at_uri,
                cid,
                record,
                silent,
            },
            ctx,
        )
        .await
        .map_err(JobError::from),
        Job::SeiranPostEditFetch { at_uri } => jobs::seiran_post_edit_fetch::handle(at_uri, ctx)
            .await
            .map_err(JobError::from),
        Job::RemoteInstanceInfoResolve { domain } => {
            jobs::remote_instance_info_resolve::handle(domain, ctx)
                .await
                .map_err(JobError::from)
        }
        Job::FollowImportProcess { request_id } => jobs::follow_import::handle(request_id, ctx)
            .await
            .map_err(JobError::from),
        Job::EmojiImportProcess { request_id } => jobs::emoji_import::handle(request_id, ctx)
            .await
            .map_err(JobError::from),
        Job::BskyListMembershipResolve { list_uri } => {
            jobs::bsky_list_membership_resolve::handle(list_uri, ctx)
                .await
                .map_err(JobError::from)
        }
        Job::PollFetch { post_id } => jobs::poll_fetch::handle(post_id, ctx)
            .await
            .map_err(JobError::from),
        Job::PostMergeCleanup {
            survivor_post_id,
            doomed_post_id,
        } => jobs::post_merge_cleanup::handle(survivor_post_id, doomed_post_id, ctx)
            .await
            .map_err(JobError::from),
        // 失敗の一時/恒久区別をジョブ自身が判断する（ApDeliveryと同様、JobErrorをネイティブに返す）。
        Job::MigrationFetchRepo { request_id } => {
            jobs::at_migration::handle_fetch_repo(request_id, ctx).await
        }
        Job::MigrationRequestPlcSignature { request_id } => {
            jobs::at_migration::handle_request_plc_signature(request_id, ctx).await
        }
        Job::MigrationImportProcess { request_id } => {
            jobs::at_migration::handle_import_process(request_id, ctx).await
        }
        Job::MigrationDeactivateSource { request_id } => {
            jobs::at_migration::handle_deactivate_source(request_id, ctx).await
        }
        Job::MigrationImportFollows { request_id } => {
            jobs::at_migration::handle_import_follows(request_id, ctx).await
        }
        Job::FetchBridgeOriginal {
            bridge_post_id,
            target_uri,
            protocol,
        } => jobs::fetch_bridge_original::handle(bridge_post_id, target_uri, protocol, ctx)
            .await
            .map_err(JobError::from),
        Job::BridgeUserLinkResolve { actor_id } => {
            jobs::bridge_user_link_resolve::handle(actor_id, ctx)
                .await
                .map_err(JobError::from)
        }
    }
}

/// ジョブの人間可読な名前を返します（ログ用）
fn job_name(job: &Job) -> &'static str {
    match job {
        Job::ActorHistorySync { .. } => "ActorHistorySync",
        Job::ApDelivery { .. } => "ApDelivery",
        Job::InboundActivityProcess { .. } => "InboundActivityProcess",
        Job::ActorMetadataResolve { .. } => "ActorMetadataResolve",
        Job::AtpRepositoryPublish { .. } => "AtpRepositoryPublish",
        Job::BskyVideoPoll { .. } => "BskyVideoPoll",
        Job::BskyImageVariant { .. } => "BskyImageVariant",
        Job::ProxyFollowSync { .. } => "ProxyFollowSync",
        Job::AccountWithdrawUnfollowAll { .. } => "AccountWithdrawUnfollowAll",
        Job::FollowRequestsBulkAccept { .. } => "FollowRequestsBulkAccept",
        Job::BskyPostCommitDeferred { .. } => "BskyPostCommitDeferred",
        Job::BskyDmSend { .. } => "BskyDmSend",
        Job::BskyDmReactionAdd { .. } => "BskyDmReactionAdd",
        Job::BskyDmReactionRemove { .. } => "BskyDmReactionRemove",
        Job::BskyDmHide { .. } => "BskyDmHide",
        Job::RemoteFollowListSync { .. } => "RemoteFollowListSync",
        Job::RemoteActorResolve { .. } => "RemoteActorResolve",
        Job::LinkResolve { .. } => "LinkResolve",
        Job::DmRecipientResolve { .. } => "DmRecipientResolve",
        Job::RemoteFeaturedSync { .. } => "RemoteFeaturedSync",
        Job::RemoteProfileRefresh { .. } => "RemoteProfileRefresh",
        Job::AlsoKnownAsVerify { .. } => "AlsoKnownAsVerify",
        Job::RemoteAlsoKnownAsSync { .. } => "RemoteAlsoKnownAsSync",
        Job::RelayFollowSync { .. } => "RelayFollowSync",
        Job::OgpFetch { .. } => "OgpFetch",
        Job::LinkCardEmbedResolve { .. } => "LinkCardEmbedResolve",
        Job::BskyGatesFetch { .. } => "BskyGatesFetch",
        Job::BskyPostEditApply { .. } => "BskyPostEditApply",
        Job::BskyNotificationProcess { .. } => "BskyNotificationProcess",
        Job::SeiranPostEditFetch { .. } => "SeiranPostEditFetch",
        Job::RemoteInstanceInfoResolve { .. } => "RemoteInstanceInfoResolve",
        Job::FollowImportProcess { .. } => "FollowImportProcess",
        Job::EmojiImportProcess { .. } => "EmojiImportProcess",
        Job::BskyListMembershipResolve { .. } => "BskyListMembershipResolve",
        Job::PollFetch { .. } => "PollFetch",
        Job::PostMergeCleanup { .. } => "PostMergeCleanup",
        Job::MigrationFetchRepo { .. } => "MigrationFetchRepo",
        Job::MigrationRequestPlcSignature { .. } => "MigrationRequestPlcSignature",
        Job::MigrationImportProcess { .. } => "MigrationImportProcess",
        Job::MigrationDeactivateSource { .. } => "MigrationDeactivateSource",
        Job::MigrationImportFollows { .. } => "MigrationImportFollows",
        Job::FetchBridgeOriginal { .. } => "FetchBridgeOriginal",
        Job::BridgeUserLinkResolve { .. } => "BridgeUserLinkResolve",
    }
}

/// 相手サーバーの障害が数日続いても諦めないジョブ（受信 Follow への Accept / Reject、他 seiran の
/// 編集の取得）のリトライ設定。
const THREE_DAY_RETRY: RetryConfig = RetryConfig {
    max_attempts: 24,
    base_delay_ms: 5000,
    max_delay_ms: 6 * 3_600_000,
};

/// ジョブ種別ごとのリトライ設定を返します
fn retry_config_for(job: &Job) -> RetryConfig {
    match job {
        Job::ActorHistorySync { .. } => RetryConfig {
            max_attempts: 3,
            base_delay_ms: 1000, // 1s → 2s → 4s
            max_delay_ms: 30_000,
        },
        // 受信 Follow への Accept / Reject は、届かないと相手側で「申請中」のまま残り、
        // 相手から送り直されることもないため、相手の一時的な障害が数日続いても届くよう
        // 合計おおむね3日（5秒から倍々で6時間に達した後は6時間おき、計23回の送り直しで
        // 約71時間）粘る。
        Job::ApDelivery {
            kind: crate::traits::ApDeliveryKind::FollowResponse { .. },
            ..
        } => THREE_DAY_RETRY,
        Job::ApDelivery { .. } => RetryConfig {
            max_attempts: 10,
            base_delay_ms: 5000,     // 5s → 10s → ... → max
            max_delay_ms: 3_600_000, // 最大1時間
        },
        Job::InboundActivityProcess { .. } => RetryConfig {
            max_attempts: 3,
            base_delay_ms: 2000,
            max_delay_ms: 60_000,
        },
        Job::ActorMetadataResolve { .. } => RetryConfig {
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 30_000,
        },
        Job::AtpRepositoryPublish { .. } => RetryConfig {
            max_attempts: 5,
            base_delay_ms: 500,
            max_delay_ms: 10_000,
        },
        Job::BskyVideoPoll { .. } => RetryConfig {
            // 固定3秒間隔・最大10回（=最大30秒）。base=max にすることで
            // 指数バックオフの式が初回からmax_delay_msにクランプされ実質固定間隔になる。
            max_attempts: 10,
            base_delay_ms: 3000,
            max_delay_ms: 3000,
        },
        Job::BskyImageVariant { .. } => RetryConfig {
            // S3 の取得・保存の一時的な失敗だけを再試行する（画像として変換できない入力は
            // ハンドラが `failed` にして終わる）。
            max_attempts: 5,
            base_delay_ms: 1000,
            max_delay_ms: 10_000,
        },
        Job::ProxyFollowSync { .. } => RetryConfig {
            max_attempts: 10,
            base_delay_ms: 5000, // ApDelivery と同様、リモートAP配送のため長めに構える
            max_delay_ms: 3_600_000,
        },
        Job::AccountWithdrawUnfollowAll { .. } => RetryConfig {
            max_attempts: 10,
            base_delay_ms: 5000, // ApDelivery/ProxyFollowSyncと同様、リモート配送を含むため長めに構える
            max_delay_ms: 3_600_000,
        },
        Job::FollowRequestsBulkAccept { .. } => RetryConfig {
            max_attempts: 10,
            base_delay_ms: 5000, // AccountWithdrawUnfollowAllと同様、AP Accept送信を含むため長めに構える
            max_delay_ms: 3_600_000,
        },
        Job::BskyPostCommitDeferred { .. } => RetryConfig {
            // BskyVideoPoll（固定3秒・最大10回=30秒）より一段余裕を持たせ、固定3秒間隔・
            // 最大20回（=60秒）動画パイプライン結合の完了を待つ。ハンドラ側でも
            // media_files.created_at からの経過時間で独立にタイムアウト判定するため
            // （70秒、jobs::bsky_post_commit_deferred 参照）、リトライ上限に達する前に
            // 時間切れでフォールバックコミットされるのが通常経路。
            max_attempts: 20,
            base_delay_ms: 3000,
            max_delay_ms: 3000,
        },
        Job::BskyDmSend { .. } => RetryConfig {
            // ApDelivery と同様、外部サービス（Bluesky公式chatサービス）への配送のため長めに構える。
            max_attempts: 10,
            base_delay_ms: 5000,
            max_delay_ms: 3_600_000,
        },
        Job::BskyDmReactionAdd { .. }
        | Job::BskyDmReactionRemove { .. }
        | Job::BskyDmHide { .. } => RetryConfig {
            // BskyDmSendと同様、外部サービスへの配送のため長めに構える。
            max_attempts: 10,
            base_delay_ms: 5000,
            max_delay_ms: 3_600_000,
        },
        Job::RemoteFollowListSync { .. } => RetryConfig {
            // ActorHistorySync と同様の軽量ベストエフォート同期。
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 30_000,
        },
        Job::RemoteActorResolve { .. } => RetryConfig {
            // ActorMetadataResolve と同様の軽量ベストエフォート解決。
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 30_000,
        },
        Job::LinkResolve { .. } => RetryConfig {
            // RemoteActorResolve と同様の軽量ベストエフォート解決。
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 30_000,
        },
        Job::DmRecipientResolve { .. } => RetryConfig {
            // RemoteActorResolve と同様の軽量ベストエフォート解決。
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 30_000,
        },
        Job::RemoteFeaturedSync { .. } => RetryConfig {
            // AlsoKnownAsVerify と同様、表示のたびに再度積まれるため軽量リトライで十分。
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 30_000,
        },
        Job::RemoteProfileRefresh { .. } => RetryConfig {
            // RemoteFeaturedSync と同様、表示のたびに再度積まれるため軽量リトライで十分。
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 30_000,
        },
        Job::AlsoKnownAsVerify { .. } => RetryConfig {
            // RemoteActorResolve と同様の軽量ベストエフォート検証。表示のたびに再度積まれる
            // ため、失敗しても次回表示時に自然にリトライされる。
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 30_000,
        },
        Job::RemoteAlsoKnownAsSync { .. } => RetryConfig {
            // AlsoKnownAsVerify と同様、表示のたびに再度積まれるため軽量リトライで十分。
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 30_000,
        },
        Job::RelayFollowSync { .. } => RetryConfig {
            // ProxyFollowSync と同様、リモートAP配送のため長めに構える
            max_attempts: 10,
            base_delay_ms: 5000,
            max_delay_ms: 3_600_000,
        },
        Job::OgpFetch { .. } => RetryConfig {
            // ActorMetadataResolve と同様の軽量ベストエフォート取得。取得できなければ
            // そのURLはカード無しのまま諦めてよい（投稿自体は既に保存済みのため実害が小さい）。
            max_attempts: 3,
            base_delay_ms: 2000,
            max_delay_ms: 30_000,
        },
        Job::LinkCardEmbedResolve { .. } => RetryConfig {
            // OgpFetch と同様の軽量ベストエフォート取得。取得できなければembed_src無しの
            // まま諦めてよい（一般URLカード表示にフォールバック、投稿自体は保存済み）。
            max_attempts: 3,
            base_delay_ms: 2000,
            max_delay_ms: 30_000,
        },
        Job::BskyGatesFetch { .. } => RetryConfig {
            // 取得失敗は「制限なし」として保存する（同期取得していたときと同じ扱い）ので、
            // リトライするのは DB 保存の失敗だけ。
            max_attempts: 3,
            base_delay_ms: 2000,
            max_delay_ms: 30_000,
        },
        Job::BskyPostEditApply { .. } => RetryConfig {
            // AppViewのインデックスを合計2〜3分待つ。それでも新しい版が出なければ、AppViewが
            // 却下した編集とみなして諦める（Bluesky上の表示も編集前のまま）。
            max_attempts: 6,
            base_delay_ms: 5000,
            max_delay_ms: 80_000,
        },
        Job::BskyNotificationProcess { .. } => RetryConfig {
            // 通知一覧からは二度と積まれない（処理済みとして記録される）ので、AppView の
            // 一時的な不調（投稿者のプロフィールの取得失敗等）を数十分は待つ。
            max_attempts: 8,
            base_delay_ms: 5000,
            max_delay_ms: 600_000,
        },
        Job::SeiranPostEditFetch { .. } => THREE_DAY_RETRY,
        Job::RemoteInstanceInfoResolve { .. } => RetryConfig {
            // ActorMetadataResolve と同様の軽量ベストエフォート取得。取得できなくても
            // 汎用デフォルト色でキャッシュして諦める（表示のリッチ化が目的のため実害は小さい）。
            max_attempts: 3,
            base_delay_ms: 2000,
            max_delay_ms: 30_000,
        },
        Job::FollowImportProcess { .. } => RetryConfig {
            // レート制限待機は `enqueue_retry` を直接呼ぶ独自経路（このリトライ設定を
            // 経由しない）。ここは真のDBエラー等、予期しない失敗時のみ使われる軽量設定。
            max_attempts: 5,
            base_delay_ms: 2000,
            max_delay_ms: 60_000,
        },
        Job::EmojiImportProcess { .. } => RetryConfig {
            // 1件ごとの失敗（画像が壊れている等）は項目の結果として記録して先へ進むので、
            // ここに来るのは DB 障害等の予期しない失敗だけ。
            max_attempts: 5,
            base_delay_ms: 2000,
            max_delay_ms: 60_000,
        },
        Job::BskyListMembershipResolve { .. } => RetryConfig {
            // ActorMetadataResolve と同様のベストエフォート取得。失敗してもキャッシュが
            // 埋まらないだけで、表示側はフェイルオープン（グレーアウトしない）にフォールバックする。
            max_attempts: 3,
            base_delay_ms: 1000,
            max_delay_ms: 30_000,
        },
        Job::PollFetch { .. } => RetryConfig {
            // RemoteInstanceInfoResolve と同様の軽量ベストエフォート取得。失敗しても
            // poll_fetched_at は進まないため、次回表示読み込み時に自然に再度積まれる。
            max_attempts: 3,
            base_delay_ms: 2000,
            max_delay_ms: 30_000,
        },
        Job::PostMergeCleanup { .. } => RetryConfig {
            // 削除予定行は既にdeleted_at済み（表示には影響しない）ため急がなくてよい。
            // DB一時障害を見越して緩めに複数回リトライする。
            max_attempts: 5,
            base_delay_ms: 5000,
            max_delay_ms: 120_000,
        },
        Job::MigrationFetchRepo { .. } => RetryConfig {
            // 外部PDSからの大きめのデータ転送（AtpRepositoryPublishと同程度）。
            // 恒久的失敗（CARデコード不能等）はJobError::Permanentで即座に諦めるため、
            // ここは真の一時的障害（ネットワーク断等）のみを想定した設定でよい。
            max_attempts: 5,
            base_delay_ms: 2000,
            max_delay_ms: 60_000,
        },
        Job::MigrationRequestPlcSignature { .. } => RetryConfig {
            // 単発の軽量API呼び出し。ユーザーもUIの「リトライ」ボタンで再投入できるため
            // 控えめな設定でよい。
            max_attempts: 3,
            base_delay_ms: 2000,
            max_delay_ms: 30_000,
        },
        Job::MigrationImportProcess { .. } => RetryConfig {
            // MigrationFetchRepoと同程度。1件ごとの単発失敗はここでリトライし、
            // 恒久的失敗（CBORデコード不能等）はJobError::Permanentで即座に諦める。
            max_attempts: 5,
            base_delay_ms: 2000,
            max_delay_ms: 60_000,
        },
        Job::MigrationDeactivateSource { .. } => RetryConfig {
            // ベストエフォート。失敗してもcompletedへ進むため軽量設定で十分。
            max_attempts: 3,
            base_delay_ms: 2000,
            max_delay_ms: 30_000,
        },
        Job::MigrationImportFollows { .. } => RetryConfig {
            // AppView取得・リモートアクター解決を1件ずつ行う（RemoteActorResolveと同程度）。
            // status確定を待たない結果整合処理のため、一時的障害は気長にリトライしてよい。
            max_attempts: 5,
            base_delay_ms: 3000,
            max_delay_ms: 60_000,
        },
        Job::FetchBridgeOriginal { .. } => RetryConfig {
            // OgpFetchと同様の軽量ベストエフォート取得。失敗しても、元ポストが後で通常の
            // 受信経路で届けば`bridge_post::link_pending_bridges_for_new_original`が
            // 受動的にリンクするため実害は小さい。
            max_attempts: 3,
            base_delay_ms: 2000,
            max_delay_ms: 30_000,
        },
        Job::BridgeUserLinkResolve { .. } => RetryConfig {
            // ActorMetadataResolveと同様の軽量ベストエフォート取得。失敗してもプロフィール
            // 表示のたびに再enqueueされる（クールダウン付き）ため、恒久的に取りこぼすことはない。
            max_attempts: 3,
            base_delay_ms: 2000,
            max_delay_ms: 30_000,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_response_retries_span_about_three_days() {
        let config = retry_config_for(&Job::ApDelivery {
            actor_id: 1,
            kind: crate::traits::ApDeliveryKind::FollowResponse {
                inbox: "https://remote.example/inbox".into(),
                activity: serde_json::json!({}),
            },
        });
        let total_ms: u64 = (0..config.max_attempts - 1)
            .map(|attempt| backoff_delay_ms(&config, attempt))
            .sum();
        let hours = total_ms / 3_600_000;
        assert!((66..=78).contains(&hours), "合計 {} 時間", hours);
    }

    #[test]
    fn backoff_grows_exponentially() {
        let config = RetryConfig {
            max_attempts: 10,
            base_delay_ms: 1000,
            max_delay_ms: 30_000,
        };
        assert_eq!(backoff_delay_ms(&config, 0), 1000);
        assert_eq!(backoff_delay_ms(&config, 1), 2000);
        assert_eq!(backoff_delay_ms(&config, 2), 4000);
        assert_eq!(backoff_delay_ms(&config, 3), 8000);
    }

    #[test]
    fn backoff_is_clamped_to_max_delay() {
        let config = RetryConfig {
            max_attempts: 10,
            base_delay_ms: 5000,
            max_delay_ms: 60_000,
        };
        assert_eq!(backoff_delay_ms(&config, 10), 60_000);
    }

    #[test]
    fn backoff_with_equal_base_and_max_is_fixed_interval() {
        // BskyVideoPoll の「固定3秒間隔」設定が成立していること
        let config = RetryConfig {
            max_attempts: 10,
            base_delay_ms: 3000,
            max_delay_ms: 3000,
        };
        for attempt in 0..10 {
            assert_eq!(backoff_delay_ms(&config, attempt), 3000);
        }
    }

    #[test]
    fn backoff_does_not_overflow_on_huge_attempt() {
        let config = RetryConfig {
            max_attempts: 100,
            base_delay_ms: 1000,
            max_delay_ms: 60_000,
        };
        // 2^attempt が u64 を溢れる領域でもパニックせず max にクランプされる
        assert_eq!(backoff_delay_ms(&config, 63), 60_000);
        assert_eq!(backoff_delay_ms(&config, 64), 60_000);
        assert_eq!(backoff_delay_ms(&config, 200), 60_000);
    }

    #[tokio::test]
    async fn engine_processes_job_via_dyn_queue() {
        // WorkerEngine が Arc<dyn JobQueue> の背後で InMemory/Redis どちらでも
        // 動作することの最小回帰テスト（InMemory で代表）。
        use crate::ap::ApClient;
        use crate::queue::InMemoryJobQueue;

        let queue: Arc<dyn JobQueue> = Arc::new(InMemoryJobQueue::new());
        let http = Arc::new(reqwest::Client::new());
        let ap_client = Arc::new(ApClient::new(http));
        let engine = WorkerEngine::new(Arc::clone(&queue), ap_client).with_max_concurrent(2);

        queue
            .enqueue(
                Job::InboundActivityProcess {
                    raw_activity: "{}".into(),
                },
                priority::NORMAL,
            )
            .await
            .unwrap();

        let shutdown = CancellationToken::new();
        let handle = tokio::spawn(engine.run(shutdown.clone()));
        // InboundActivityProcess は未実装スタブで即 Ok を返すので短時間で完了するはず
        tokio::time::sleep(Duration::from_millis(100)).await;
        shutdown.cancel();
        tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .expect("停止の合図で戻らない")
            .unwrap();
    }
}
