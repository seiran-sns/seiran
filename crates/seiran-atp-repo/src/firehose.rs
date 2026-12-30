//! Jetstream（Bluesky公式の軽量フィルタ済みFirehose）WebSocket クライアント
//!
//! `wss://jetstream1.us-east.bsky.network/subscribe` に `wantedCollections` を指定して
//! 接続し、`app.bsky.feed.post`（新規投稿）と `app.bsky.feed.like`（リアクション連携）の
//! create/delete のみを受信する。Jetstream は Relay Firehose を購読して dag-cbor から
//! 既にJSONへデコード済みのレコードを配信するため、CBOR/CAR/CIDの自前デコードは不要。
//!
//! 投稿はイベントに同梱されるレコード本体（text/createdAt）をそのまま保存する
//! （Jetstream はほぼリアルタイムなので、AppView からの再取得は不要）。`record.reply.parent.uri` が付いている場合は、その親投稿が
//! `posts.at_uri` として既知（＝こちらの投稿への返信）かを調べ、既知なら
//! `posts.reply_to_post_id` を設定してリプライとして保存する。

use seiran_common::atp::inbound::{
    self, Announce, InboundDeps, InboundSubjectRecord, LikeExtras, PostAnnouncement, subject_uri_of,
};
use seiran_common::atp::ingest::{
    BskyIngestOutcome, BskyPostAuthor, GateFetch, IngestMode, ParsedPostRecord, parse_post_record,
    prepare_bsky_post, save_bsky_post,
};
use seiran_common::remote_inbound;
use seiran_common::repository::bsky_ingest;
use seiran_common::repository::{PgSiteSettingsRepository, SiteSettingsRepository};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::Value as JsonValue;
use sqlx::PgPool;
use tokio::time::sleep;
use tokio_tungstenite::tungstenite::Message;

use crate::heartbeat::{self, Backoff, Heartbeat};

use seiran_common::jetstream_control::fetch_wanted_dids_touch;
use seiran_common::repository::{
    PgPostRepository, PgReactionRepository, PostRepository, ReactionRepository,
};
use seiran_common::traits::JobQueue;
use seiran_common::{CancellationToken, StreamHub};

const JETSTREAM_SUBSCRIBE_URL: &str = "wss://jetstream1.us-east.bsky.network/subscribe";

const JETSTREAM_COLLECTIONS: [&str; 3] = [
    "app.bsky.feed.post",
    "app.bsky.feed.like",
    "app.bsky.feed.repost",
];

/// `wantedDids` 絞り込みリスト（フォロイー + リストメンバーの Bsky DID 集合）を
/// 送り直すべきか、受信ループ内で定期ポーリングする間隔。フォロー変更等は
/// リアルタイム性が必須ではないので、短すぎない間隔で十分（DBポーリング負荷を抑える）。
const WANTED_DIDS_POLL_INTERVAL: Duration = Duration::from_secs(30);

/// サーバー停止中に発生したイベントを取りこぼさないよう、直近処理した Jetstream
/// イベントの `time_us`（マイクロ秒 Unix タイムスタンプ）を `site_settings`
/// （汎用KVテーブル。Doc1 §1.11）に永続化し、再接続時に `cursor` パラメータとして
/// 引き継ぐ。書き込み頻度を抑えるため、受信ループ内で一定間隔ごとにのみ保存する。
const JETSTREAM_CURSOR_KEY: &str = "jetstream_cursor";
const JETSTREAM_CURSOR_SAVE_INTERVAL: Duration = Duration::from_secs(5);

/// Jetstream 接続を維持し続ける（エラー時は指数バックオフで再接続）。`stop` が発火したら
/// カーソルを保存して戻る。複数プロセスのうち1つだけで動かす（`seiran_common::leader`）。
pub async fn run(
    pool: PgPool,
    http: Arc<reqwest::Client>,
    stream_hub: Arc<StreamHub>,
    job_queue: Arc<dyn JobQueue>,
    stop: CancellationToken,
) {
    let mut backoff = Backoff::new();

    while !stop.is_cancelled() {
        let started_at = tokio::time::Instant::now();
        match connect_and_process(&pool, &http, &stream_hub, &job_queue, &stop).await {
            Ok(()) => {
                backoff.reset();
            }
            Err(e) => {
                let wait = backoff.after_failure(started_at);
                tracing::error!(
                    "[Jetstream] エラー: {}。{}秒後に再接続します。",
                    e,
                    wait.as_secs()
                );
                tokio::select! {
                    _ = stop.cancelled() => {}
                    _ = sleep(wait) => {}
                }
            }
        }
    }
}

async fn load_jetstream_cursor(pool: &PgPool) -> Option<i64> {
    PgSiteSettingsRepository::new(pool.clone())
        .get(JETSTREAM_CURSOR_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
}

async fn save_jetstream_cursor(pool: &PgPool, time_us: i64) {
    if let Err(e) = PgSiteSettingsRepository::new(pool.clone())
        .set(JETSTREAM_CURSOR_KEY, &time_us.to_string())
        .await
    {
        tracing::error!("[Jetstream] cursor保存失敗: {}", e);
    }
}

/// cursorの`time_us`だけを取り出すための最小限のパース対象（`identity`/`account`
/// イベントも含め、全メッセージ種別に付与される）。
#[derive(Deserialize)]
struct JetstreamTimeUs {
    time_us: i64,
}

/// Jetstream の接続 URL。`wantedDids` は URL に載せず、接続後に `options_update` で送る
/// （`build_options_update`）。DID 1件で約44文字増えるので、URL に載せると200件弱で
/// Jetstream が `414 URI Too Long` を返して接続できなくなる。
///
/// `requireHello=true` にすると、Jetstream は最初の `options_update` を受け取るまで
/// cursor からの再送も含めてイベントを流さない。これを付けないと、絞り込みを送るまでの
/// 間に全アカウントのイベントが流れてくる。
fn build_jetstream_url(cursor: Option<i64>) -> String {
    let mut url = format!("{JETSTREAM_SUBSCRIBE_URL}?requireHello=true");
    for collection in JETSTREAM_COLLECTIONS {
        url.push_str("&wantedCollections=");
        url.push_str(collection);
    }
    if let Some(c) = cursor {
        url.push_str(&format!("&cursor={}", c));
    }
    url
}

/// 購読条件を丸ごと置き換える `options_update` メッセージ（Jetstream は受け取った内容で
/// 絞り込みを差し替えるので、`wantedCollections` も毎回送る）。対象DIDが1件も無ければ
/// `None`。`wantedDids` が空の `options_update` は「全アカウント」を意味するので送らない。
fn build_options_update(wanted_dids: &[String]) -> Option<String> {
    if wanted_dids.is_empty() {
        return None;
    }
    let msg = serde_json::json!({
        "type": "options_update",
        "payload": {
            "wantedCollections": JETSTREAM_COLLECTIONS,
            "wantedDids": wanted_dids,
            "maxMessageSizeBytes": 0,
        },
    });
    Some(msg.to_string())
}

/// 取り込む相手の DID 集合を取り直す。合図（`jetstream_control`）を DID 集合より先に
/// 読む。逆順だと、その間に入ったフォローを合図の変化として検知できず、次の変更まで
/// 取り込まれない。取得に失敗したときは空集合として扱わない（絞り込みなしになる）。
async fn load_wanted_dids(
    pool: &PgPool,
) -> Result<(Option<chrono::DateTime<chrono::Utc>>, Vec<String>), String> {
    let touch = fetch_wanted_dids_touch(pool).await;
    let dids = bsky_ingest::wanted_dids(pool)
        .await
        .map_err(|e| format!("wantedDids取得失敗: {}", e))?;
    Ok((touch, dids))
}

/// 取り込む相手（ローカルユーザーのフォロー先・リストのメンバー）が1件も無い間は、
/// 接続せずに `wantedDids` の変更の合図を待つ。合図が変わるか `stop` が発火したら戻り、
/// 呼び出し元が DID 集合を取り直す。
///
/// 待っている間は取り込む相手がいないので、その間のイベントは要らない。合図の時刻を
/// cursor にして、古い cursor から何日分ものイベントを読み直さないようにする。
async fn wait_for_wanted_dids(
    pool: &PgPool,
    touch_at_start: Option<chrono::DateTime<chrono::Utc>>,
    stop: &CancellationToken,
) -> Result<(), String> {
    tracing::info!("[Jetstream] 取り込む Bsky アカウントが無いため、接続せずに待機します。");
    let mut poll = tokio::time::interval(WANTED_DIDS_POLL_INTERVAL);
    poll.tick().await; // 初回tickは即座に発火するので消費しておく
    loop {
        tokio::select! {
            _ = stop.cancelled() => return Ok(()),
            _ = poll.tick() => {
                let current = fetch_wanted_dids_touch(pool).await;
                if current != touch_at_start {
                    if let Some(touched_at) = current {
                        save_jetstream_cursor(pool, touched_at.timestamp_micros()).await;
                    }
                    tracing::info!("[Jetstream] wantedDids変更を検知。接続を試みます。");
                    return Ok(());
                }
            }
        }
    }
}

async fn connect_and_process(
    pool: &PgPool,
    http: &Arc<reqwest::Client>,
    stream_hub: &Arc<StreamHub>,
    job_queue: &Arc<dyn JobQueue>,
    stop: &CancellationToken,
) -> Result<(), String> {
    let (mut wanted_dids_touch, wanted_dids) = load_wanted_dids(pool).await?;
    let Some(options_update) = build_options_update(&wanted_dids) else {
        return wait_for_wanted_dids(pool, wanted_dids_touch, stop).await;
    };
    let cursor = load_jetstream_cursor(pool).await;
    let url = build_jetstream_url(cursor);
    tracing::info!(
        "[Jetstream] 接続中（wantedDids {}件）: {}",
        wanted_dids.len(),
        url
    );

    let mut ws_stream = heartbeat::connect(&url).await?;
    ws_stream
        .send(Message::Text(options_update))
        .await
        .map_err(|e| format!("options_update 送信失敗: {}", e))?;

    tracing::info!("[Jetstream] 接続成功。イベント受信中...");

    let mut last_saved_at = tokio::time::Instant::now() - JETSTREAM_CURSOR_SAVE_INTERVAL;
    let mut last_time_us: Option<i64> = None;
    let mut wanted_dids_poll = tokio::time::interval(WANTED_DIDS_POLL_INTERVAL);
    wanted_dids_poll.tick().await; // 初回tickは即座に発火するので消費しておく

    let mut heartbeat = Heartbeat::start();

    loop {
        tokio::select! {
            // 上から順に確かめる。途絶えの判定は、届いているメッセージを読み終えてから行う
            // （`Heartbeat`）。受信が続いても他の処理に番が回るよう、停止と購読条件の更新は
            // 受信より先に置く。
            biased;
            _ = stop.cancelled() => {
                // 処理し終えたイベントまでを保存し、引き継いだプロセスがその続きから読む。
                if let Some(time_us) = last_time_us {
                    save_jetstream_cursor(pool, time_us).await;
                }
                tracing::info!("[Jetstream] 停止します。");
                return Ok(());
            }
            _ = wanted_dids_poll.tick() => {
                if fetch_wanted_dids_touch(pool).await == wanted_dids_touch {
                    continue;
                }
                // 接続したまま絞り込みだけ差し替える。再接続すると cursor から読み直しになる。
                let (touch, dids) = load_wanted_dids(pool).await?;
                let Some(options_update) = build_options_update(&dids) else {
                    // 取り込む相手がいなくなった。切断して、接続せずに待つ側へ回る。
                    if let Some(time_us) = last_time_us {
                        save_jetstream_cursor(pool, time_us).await;
                    }
                    let _ = ws_stream.close(None).await;
                    return Ok(());
                };
                ws_stream
                    .send(Message::Text(options_update))
                    .await
                    .map_err(|e| format!("options_update 送信失敗: {}", e))?;
                wanted_dids_touch = touch;
                tracing::info!("[Jetstream] wantedDidsを更新しました（{}件）。", dids.len());
            }
            msg = ws_stream.next() => {
                let Some(msg) = msg else { break; };
                let msg = msg.map_err(|e| format!("WebSocket 受信エラー: {}", e))?;
                heartbeat.received(matches!(msg, Message::Text(_)));

                if let Message::Text(text) = msg {
                    let time_us = serde_json::from_str::<JetstreamTimeUs>(&text).ok().map(|t| t.time_us);
                    if let Some(time_us) = time_us
                        && last_saved_at.elapsed() >= JETSTREAM_CURSOR_SAVE_INTERVAL
                    {
                        save_jetstream_cursor(pool, time_us).await;
                        last_saved_at = tokio::time::Instant::now();
                    }

                    if let Err(e) = process_message(&text, pool, http, stream_hub, job_queue).await {
                        tracing::error!("[Jetstream] メッセージ処理エラー（スキップ）: {}", e);
                    }
                    last_time_us = time_us.or(last_time_us);
                }
            }
            alive = heartbeat.tick() => {
                if let Err(e) = alive {
                    // 最後に受信したところから読み直す。
                    if let Some(time_us) = last_time_us {
                        save_jetstream_cursor(pool, time_us).await;
                    }
                    return Err(e);
                }
                ws_stream
                    .send(Message::Ping(Vec::new()))
                    .await
                    .map_err(|e| format!("ping 送信失敗: {}", e))?;
            }
        }
    }

    Ok(())
}

/// Jetstream の commit イベント（`kind: "commit"`）。`identity`/`account` は無視する。
#[derive(Deserialize)]
struct JetstreamEvent {
    did: String,
    kind: String,
    commit: Option<JetstreamCommit>,
}

#[derive(Deserialize)]
struct JetstreamCommit {
    operation: String, // "create" | "update" | "delete"
    collection: String,
    rkey: String,
    /// create/update のみ存在。デコード済みのレコード本体（レコードの生 JSON）。
    #[serde(default)]
    record: Option<JsonValue>,
    /// create/update のみ存在。
    #[serde(default)]
    cid: Option<String>,
}

async fn process_message(
    text: &str,
    pool: &PgPool,
    http: &Arc<reqwest::Client>,
    stream_hub: &Arc<StreamHub>,
    job_queue: &Arc<dyn JobQueue>,
) -> Result<(), String> {
    let event: JetstreamEvent =
        serde_json::from_str(text).map_err(|e| format!("JSON パースエラー: {}", e))?;

    if event.kind != "commit" {
        return Ok(());
    }
    let Some(commit) = event.commit else {
        return Ok(());
    };
    let deps = FirehoseDeps {
        pool: pool.clone(),
        http: Arc::clone(http),
        stream_hub: Arc::clone(stream_hub),
        job_queue: Arc::clone(job_queue),
    };
    match commit.collection.as_str() {
        "app.bsky.feed.post" => handle_post_commit(deps, event.did, commit).await,
        "app.bsky.feed.repost" => {
            handle_repost_commit(deps, event.did, commit);
            Ok(())
        }
        "app.bsky.feed.like" => {
            handle_like_commit(deps, event.did, commit);
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Jetstream 受信処理が共通して使う共有資源（各処理を`tokio::spawn`へ渡すため所有版）。
#[derive(Clone)]
struct FirehoseDeps {
    pool: PgPool,
    http: Arc<reqwest::Client>,
    stream_hub: Arc<StreamHub>,
    job_queue: Arc<dyn JobQueue>,
}

impl FirehoseDeps {
    fn inbound(&self) -> InboundDeps<'_> {
        InboundDeps {
            pool: &self.pool,
            job_queue: &self.job_queue,
            http: &self.http,
            stream_hub: &self.stream_hub,
        }
    }
}

/// この DID のアクターが「ローカルユーザーにフォローされている」、または「いずれかのリストに
/// 含まれている」場合のみ保存対象とする（リスト機能 #63: 誰にもフォローされていないBskyユーザー
/// でも、リストに入れれば投稿を受信できる）。単に actors テーブルに存在するだけでは不十分
/// （いいね等をきっかけに resolve_or_upsert_bsky_actor で無関係なアクターが actors へ upsert
/// され、その投稿まで際限なく取り込まれてしまうため）。
/// 凍結中のアクターは対象外。
async fn find_saveable_bsky_author(
    pool: &PgPool,
    did: &str,
) -> Result<Option<BskyPostAuthor>, String> {
    let row = bsky_ingest::saveable_author(pool, did)
        .await
        .map_err(|e| format!("DB検索失敗: {}", e))?;
    Ok(row.map(|row| BskyPostAuthor {
        actor_id: row.id,
        username: row.username,
        display_name: row.display_name,
        avatar_url: row.avatar_url,
    }))
}

/// `app.bsky.feed.post` の create/delete を処理する。保存対象の新規投稿だけを、別タスクで保存する。
async fn handle_post_commit(
    deps: FirehoseDeps,
    did: String,
    commit: JetstreamCommit,
) -> Result<(), String> {
    let at_uri = format!("at://{}/app.bsky.feed.post/{}", did, commit.rkey);
    if commit.operation == "delete" {
        tokio::spawn(async move {
            handle_inbound_post_delete(&deps.pool, &at_uri).await;
        });
        return Ok(());
    }
    if commit.operation == "update" {
        return queue_post_edit(&deps, &did, at_uri, commit).await;
    }
    if commit.operation != "create" {
        return Ok(());
    }
    let (Some(record), Some(cid)) = (commit.record, commit.cid) else {
        return Ok(());
    };
    let Some(parsed) = parse_post_record(&did, &record, cid) else {
        return Ok(());
    };
    let Some(author) = find_saveable_bsky_author(&deps.pool, &did).await? else {
        return Ok(());
    };

    let already_saved = bsky_ingest::post_exists_by_at_uri(&deps.pool, &at_uri)
        .await
        .map_err(|e| format!("重複チェック失敗: {}", e))?;
    if already_saved {
        return Ok(());
    }

    tracing::info!("[Jetstream] 新規ポスト検出: {}", at_uri);
    tokio::spawn(async move {
        save_new_bsky_post(deps, did, at_uri, parsed, author).await;
    });
    Ok(())
}

/// 投稿の編集（`update`）を反映するジョブを積む。レコードの内容はここでは使わない
/// （AppView が採用した版だけを反映する、`Job::BskyPostEditApply`）。他 seiran の投稿は、AppView の
/// 採否によらず元サーバーの編集を反映する（`Job::SeiranPostEditFetch`）。
async fn queue_post_edit(
    deps: &FirehoseDeps,
    did: &str,
    at_uri: String,
    commit: JetstreamCommit,
) -> Result<(), String> {
    let Some(cid) = commit.cid else {
        return Ok(());
    };
    if find_saveable_bsky_author(&deps.pool, did).await?.is_none() {
        return Ok(());
    }
    let from_seiran = commit
        .record
        .is_some_and(|record| record.get("seiranPost").is_some());
    if from_seiran {
        seiran_common::atp::ingest::queue_seiran_edit_fetch(&deps.job_queue, &at_uri).await?;
    }
    deps.job_queue
        .enqueue(
            seiran_common::Job::BskyPostEditApply { at_uri, cid },
            seiran_common::job_priority::NORMAL,
        )
        .await
        .map_err(|e| format!("BskyPostEditApply enqueue失敗: {}", e))
}

/// 解析済みの投稿を共通の取り込み処理（`seiran_common::atp::ingest`）で保存し、新規に保存
/// できたらローカルフォロワーへ通知・配信する。
async fn save_new_bsky_post(
    deps: FirehoseDeps,
    did: String,
    at_uri: String,
    parsed: ParsedPostRecord,
    author: BskyPostAuthor,
) {
    let pool = &deps.pool;
    let Some(incoming) =
        prepare_bsky_post(pool, &did, &at_uri, parsed, author, IngestMode::Received).await
    else {
        return;
    };
    // 保存に失敗したら（DB 接続プールの枯渇など）、時間を置いて最初からやり直す。保存は
    // 投稿本体と付帯情報を1つのトランザクションで行うので、失敗した試行は何も残さない。
    // Jetstream のイベントはここで捨てると二度と届かないため読み飛ばさない。イベントの
    // 中身（レコード本体）はこのタスクが持っているので、キューを経由せずこの場で再試行する。
    for attempt in 1..=JETSTREAM_SAVE_ATTEMPTS {
        match save_bsky_post(
            pool,
            &deps.job_queue,
            &deps.http,
            &incoming,
            &GateFetch::Inline,
        )
        .await
        {
            Ok(BskyIngestOutcome::Inserted { post_id }) => {
                inbound::announce_post(
                    pool,
                    &deps.stream_hub,
                    &incoming,
                    post_id,
                    PostAnnouncement::NotifyAndBroadcast,
                )
                .await;
                return;
            }
            Ok(_) => return,
            Err(e) if attempt < JETSTREAM_SAVE_ATTEMPTS => {
                let wait = JETSTREAM_SAVE_RETRY_BASE * 2u32.pow(attempt - 1);
                tracing::warn!(
                    "[Jetstream] 保存失敗: {}: {} → {}ms後にやり直します (attempt {}/{})",
                    at_uri,
                    e,
                    wait.as_millis(),
                    attempt,
                    JETSTREAM_SAVE_ATTEMPTS
                );
                tokio::time::sleep(wait).await;
            }
            Err(e) => {
                tracing::error!(
                    "[Jetstream] 保存失敗（諦めます）: {}: {} (attempt {}/{})",
                    at_uri,
                    e,
                    attempt,
                    JETSTREAM_SAVE_ATTEMPTS
                );
            }
        }
    }
}

/// Jetstream で受けた投稿の保存を試みる回数と、最初のやり直しまでの待ち時間（以後は倍々）。
/// 受信 Activity の処理（`Job::InboundActivityProcess`）と同じく、3回・2秒から。
const JETSTREAM_SAVE_ATTEMPTS: u32 = 3;
const JETSTREAM_SAVE_RETRY_BASE: std::time::Duration = std::time::Duration::from_secs(2);

/// `app.bsky.feed.repost` の create/delete を別タスクで処理する。
fn handle_repost_commit(deps: FirehoseDeps, did: String, commit: JetstreamCommit) {
    let at_uri = format!("at://{}/app.bsky.feed.repost/{}", did, commit.rkey);
    if commit.operation == "delete" {
        // `at_uri`ベースの論理削除は投稿・リポストで共通（`handle_inbound_post_delete`、
        // `soft_delete_by_at_uri`は対象コレクションを問わない）。
        tokio::spawn(async move {
            handle_inbound_post_delete(&deps.pool, &at_uri).await;
        });
        return;
    }
    if commit.operation != "create" {
        return;
    }
    let Some(record) = commit.record else {
        return;
    };
    let Some(subject_uri) = subject_uri_of(&record) else {
        return;
    };
    let created_at = inbound::created_at_of(&record);
    tokio::spawn(async move {
        let received = inbound::receive_repost(
            deps.inbound(),
            &InboundSubjectRecord {
                did: &did,
                at_uri: &at_uri,
                subject_uri: &subject_uri,
            },
            created_at,
        )
        .await;
        if let Err(e) = received {
            tracing::error!("[Jetstream/Repost] {}: {}", at_uri, e);
        }
    });
}

/// `app.bsky.feed.like` の create/delete を別タスクで処理する。
fn handle_like_commit(deps: FirehoseDeps, did: String, commit: JetstreamCommit) {
    let at_uri = format!("at://{}/app.bsky.feed.like/{}", did, commit.rkey);
    match commit.operation.as_str() {
        "create" => {
            let Some(record) = commit.record else {
                return;
            };
            let Some(subject_uri) = subject_uri_of(&record) else {
                return;
            };
            let extras = LikeExtras::from_record(&record);
            tokio::spawn(async move {
                let received = inbound::receive_like(
                    deps.inbound(),
                    &InboundSubjectRecord {
                        did: &did,
                        at_uri: &at_uri,
                        subject_uri: &subject_uri,
                    },
                    &extras,
                    Announce::Yes,
                )
                .await;
                if let Err(e) = received {
                    tracing::error!("[Jetstream/Like] {}: {}", at_uri, e);
                }
            });
        }
        "delete" => {
            tokio::spawn(async move {
                handle_inbound_like_delete(&deps.pool, &deps.stream_hub, &at_uri).await;
            });
        }
        _ => {}
    }
}

/// ATP Like（`app.bsky.feed.like`）の削除（Unlike）を検知した際の処理。
async fn handle_inbound_like_delete(pool: &PgPool, stream_hub: &StreamHub, at_uri: &str) {
    let deleted = match PgReactionRepository::new(pool.clone())
        .delete_by_at_uri(at_uri)
        .await
    {
        Ok(d) => d,
        Err(e) => {
            tracing::error!("[Jetstream/Unlike] reactions DELETE 失敗: {}", e);
            return;
        }
    };
    let Some(deleted) = deleted else {
        return; // 元々知らないリアクションだった（重複 delete イベント等）
    };
    tracing::info!(
        "[Jetstream/Unlike] post {} のリアクションを取消（at_uri={}）",
        deleted.post_id,
        at_uri
    );
    remote_inbound::on_reaction_removed(pool, stream_hub, &deleted).await;
}

/// ATP 投稿（`app.bsky.feed.post`）の削除を検知した際の処理。取り込み済み（`at_uri` 保存済み）の
/// 投稿のみ論理削除する。`did`はJetstreamのcommitのリポジトリ所有者そのものなので、Likeの削除と
/// 同様になりすまし確認は不要（`at_uri`自体がdidから組み立てられており、他者のdidの投稿を指せない）。
async fn handle_inbound_post_delete(pool: &PgPool, at_uri: &str) {
    let posts_repo = PgPostRepository::new(pool.clone());
    match posts_repo.soft_delete_by_at_uri(at_uri).await {
        Ok(Some((post_id, _actor_id))) => {
            tracing::info!("[Jetstream] 投稿 {} を削除（at_uri={}）", post_id, at_uri);
        }
        Ok(None) => {
            // 元々取り込んでいない投稿だった（フォロー対象外だった等）
        }
        Err(e) => {
            tracing::error!("[Jetstream] posts (delete) UPDATE 失敗: {}", e);
        }
    }
}

#[cfg(test)]
mod facet_tests {
    use super::*;

    #[test]
    fn jetstream_url_keeps_dids_out_and_waits_for_hello() {
        let url = build_jetstream_url(Some(1));
        assert!(url.contains("requireHello=true"));
        assert!(url.contains("wantedCollections=app.bsky.feed.repost"));
        assert!(url.contains("&cursor=1"));
        assert!(!url.contains("wantedDids"));
    }

    #[test]
    fn options_update_requires_wanted_dids() {
        assert_eq!(build_options_update(&[]), None);
        let msg = build_options_update(&["did:plc:a".to_string()]).unwrap();
        let v: JsonValue = serde_json::from_str(&msg).unwrap();
        assert_eq!(v["type"], "options_update");
        assert_eq!(v["payload"]["wantedDids"][0], "did:plc:a");
        assert_eq!(v["payload"]["wantedCollections"][2], "app.bsky.feed.repost");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(labels: Option<JsonValue>) -> JsonValue {
        let mut r = serde_json::json!({
            "text": "hi",
            "createdAt": "2026-11-21T00:00:00.000Z",
        });
        if let Some(labels) = labels {
            r["labels"] = labels;
        }
        r
    }

    #[test]
    fn media_self_label_marks_attachments_sensitive() {
        let labeled = record(Some(serde_json::json!({
            "$type": "com.atproto.label.defs#selfLabels",
            "values": [{"val": "porn"}],
        })));
        let parsed = parse_post_record("did:plc:x", &labeled, "cid".into()).unwrap();
        assert!(parsed.attachments_sensitive);

        let plain = parse_post_record("did:plc:x", &record(None), "cid".into()).unwrap();
        assert!(!plain.attachments_sensitive);
    }
}
