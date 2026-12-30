//! `app.bsky.graph.block` の無絞り込みJetstream監視。
//!
//! Bluesky公式APIには「自分をブロックしている人一覧」を返すエンドポイントが無い
//! （プライバシー保護のため意図的に非公開）ため、ポーリングでは相手発ブロックを検知できない。
//! 代わりに Jetstream で `app.bsky.graph.block` レコードのコミットをリアルタイム購読し、
//! `subject`（ブロックされた側のDID）がローカルユーザーのものと一致するイベントだけを拾う。
//!
//! `firehose.rs`（`app.bsky.feed.post`/`app.bsky.feed.like`、`wantedDids`で絞り込み）とは
//! 別の独立したJetstream接続にする。ブロックする側は seiran ユーザーをフォローしているとは
//! 限らない（見ず知らずの相手からもブロックされうる）ため、`wantedDids`による絞り込みは
//! 使えず、コレクション全体を無絞り込みで受信する必要がある。実測ではこのコレクションの
//! イベントは全世界で約2件/秒程度（1日あたり約18万件）であり、無絞り込みでも現実的な負荷。

use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::Value as JsonValue;
use sqlx::PgPool;
use tokio::time::sleep;
use tokio_tungstenite::tungstenite::Message;

use crate::heartbeat::{self, Backoff, Heartbeat};

use seiran_common::CancellationToken;
use seiran_common::repository::{
    ActorRepository, BlockRepository, PgActorRepository, PgBlockRepository,
    PgSiteSettingsRepository, SiteSettingsRepository,
};
use seiran_common::traits::JobQueue;

use seiran_common::atp::inbound::resolve_or_upsert_bsky_actor;

const JETSTREAM_BLOCK_URL: &str =
    "wss://jetstream1.us-east.bsky.network/subscribe?wantedCollections=app.bsky.graph.block";

/// cursor永続化キー（`site_settings`）。`firehose.rs`の`jetstream_cursor`と衝突しないよう
/// 別キーにする。
const BLOCK_CURSOR_KEY: &str = "jetstream_block_cursor";
const CURSOR_SAVE_INTERVAL: Duration = Duration::from_secs(5);

/// 無絞り込みの Jetstream 接続を維持し続ける（エラー時は指数バックオフで再接続）。
/// `stop` が発火したらカーソルを保存して戻る。post/like 用の接続（`firehose.rs`）とは
/// 別々に担当を決める（`seiran_common::leader`、`docs/protocols.md` 10節）。
pub async fn run(
    pool: PgPool,
    job_queue: Arc<dyn JobQueue>,
    http: Arc<reqwest::Client>,
    stop: CancellationToken,
) {
    let mut backoff = Backoff::new();
    while !stop.is_cancelled() {
        let started_at = tokio::time::Instant::now();
        match connect_and_process(&pool, &job_queue, &http, &stop).await {
            Ok(()) => {
                backoff.reset();
            }
            Err(e) => {
                let wait = backoff.after_failure(started_at);
                tracing::error!(
                    "[Jetstream/BlockWatch] エラー: {}。{}秒後に再接続します。",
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

async fn load_cursor(pool: &PgPool) -> Option<i64> {
    PgSiteSettingsRepository::new(pool.clone())
        .get(BLOCK_CURSOR_KEY)
        .await
        .ok()
        .flatten()
        .and_then(|v| v.parse::<i64>().ok())
}

async fn save_cursor(pool: &PgPool, time_us: i64) {
    if let Err(e) = PgSiteSettingsRepository::new(pool.clone())
        .set(BLOCK_CURSOR_KEY, &time_us.to_string())
        .await
    {
        tracing::error!("[Jetstream/BlockWatch] cursor保存失敗: {}", e);
    }
}

#[derive(Deserialize)]
struct JetstreamTimeUs {
    time_us: i64,
}

#[derive(Deserialize)]
struct JetstreamEvent {
    did: String,
    kind: String,
    commit: Option<JetstreamCommit>,
}

#[derive(Deserialize)]
struct JetstreamCommit {
    operation: String, // "create" | "delete"（"update"はブロックには存在しない）
    collection: String,
    rkey: String,
    #[serde(default)]
    record: Option<JsonValue>,
}

async fn connect_and_process(
    pool: &PgPool,
    job_queue: &Arc<dyn JobQueue>,
    http: &Arc<reqwest::Client>,
    stop: &CancellationToken,
) -> Result<(), String> {
    let cursor = load_cursor(pool).await;
    let mut url = JETSTREAM_BLOCK_URL.to_string();
    if let Some(c) = cursor {
        url.push_str(&format!("&cursor={}", c));
    }
    tracing::info!("[Jetstream/BlockWatch] 接続中: {}", url);

    let mut ws_stream = heartbeat::connect(&url).await?;

    tracing::info!("[Jetstream/BlockWatch] 接続成功。イベント受信中...");

    let mut last_saved_at = tokio::time::Instant::now() - CURSOR_SAVE_INTERVAL;
    let mut last_time_us: Option<i64> = None;

    let mut heartbeat = Heartbeat::start();

    loop {
        let msg = tokio::select! {
            // 途絶えの判定は、届いているメッセージを読み終えてから行う（`Heartbeat`）。
            biased;
            _ = stop.cancelled() => {
                // 処理し終えたイベントまでを保存し、引き継いだプロセスがその続きから読む。
                if let Some(time_us) = last_time_us {
                    save_cursor(pool, time_us).await;
                }
                tracing::info!("[Jetstream/BlockWatch] 停止します。");
                return Ok(());
            }
            msg = ws_stream.next() => msg,
            alive = heartbeat.tick() => {
                if let Err(e) = alive {
                    // 最後に受信したところから読み直す。
                    if let Some(time_us) = last_time_us {
                        save_cursor(pool, time_us).await;
                    }
                    return Err(e);
                }
                ws_stream
                    .send(Message::Ping(Vec::new()))
                    .await
                    .map_err(|e| format!("ping 送信失敗: {}", e))?;
                continue;
            }
        };
        let Some(msg) = msg else { break };
        let msg = msg.map_err(|e| format!("WebSocket 受信エラー: {}", e))?;
        heartbeat.received(matches!(msg, Message::Text(_)));
        let Message::Text(text) = msg else { continue };

        let time_us = serde_json::from_str::<JetstreamTimeUs>(&text)
            .ok()
            .map(|t| t.time_us);
        if let Some(time_us) = time_us
            && last_saved_at.elapsed() >= CURSOR_SAVE_INTERVAL
        {
            save_cursor(pool, time_us).await;
            last_saved_at = tokio::time::Instant::now();
        }

        if let Err(e) = process_message(&text, pool, job_queue, http).await {
            tracing::error!(
                "[Jetstream/BlockWatch] メッセージ処理エラー（スキップ）: {}",
                e
            );
        }
        last_time_us = time_us.or(last_time_us);
    }

    Ok(())
}

async fn process_message(
    text: &str,
    pool: &PgPool,
    job_queue: &Arc<dyn JobQueue>,
    http: &Arc<reqwest::Client>,
) -> Result<(), String> {
    let event: JetstreamEvent =
        serde_json::from_str(text).map_err(|e| format!("JSON パースエラー: {}", e))?;

    if event.kind != "commit" {
        return Ok(());
    }
    let Some(commit) = event.commit else {
        return Ok(());
    };
    if commit.collection != "app.bsky.graph.block" {
        return Ok(());
    }

    let actor_repo = PgActorRepository::new(pool.clone());
    let block_repo = PgBlockRepository::new(pool.clone());

    match commit.operation.as_str() {
        "create" => {
            let Some(record) = commit.record else {
                return Ok(());
            };
            let Some(subject_did) = record.get("subject").and_then(|v| v.as_str()) else {
                return Ok(());
            };

            // subjectがローカルユーザーでなければ無関係のブロック（大半のイベントはここで
            // 早期リターンする）。
            let Some(local_actor) = actor_repo
                .find_by_did(subject_did)
                .await
                .map_err(|e| format!("DB検索失敗: {}", e))?
            else {
                return Ok(());
            };
            if local_actor.actor_type != "local" {
                return Ok(());
            }

            let blocker_actor_id = resolve_or_upsert_bsky_actor(pool, job_queue, http, &event.did)
                .await
                .map_err(|e| format!("blocker アクター解決失敗: {}", e))?;

            block_repo
                .insert(blocker_actor_id, local_actor.id, Some(&commit.rkey))
                .await
                .map_err(|e| format!("blocks INSERT 失敗: {}", e))?;

            tracing::info!(
                "[Jetstream/BlockWatch] {} が '{}' をブロック（記録完了）",
                event.did,
                local_actor.username
            );
        }
        "delete" => {
            // Jetstreamのdeleteイベントはレコード本体（subject）を伴わないため、
            // did（blocker）+ rkeyの組でしか該当行を特定できない。
            let Some(blocker) = actor_repo
                .find_by_did(&event.did)
                .await
                .map_err(|e| format!("DB検索失敗: {}", e))?
            else {
                return Ok(()); // 未知のDID（ローカルユーザーをブロックしたことが無い）
            };

            block_repo
                .delete_by_blocker_and_rkey(blocker.id, &commit.rkey)
                .await
                .map_err(|e| format!("blocks DELETE 失敗: {}", e))?;

            tracing::info!(
                "[Jetstream/BlockWatch] {} のブロック解除を検知（rkey={}）",
                event.did,
                commit.rkey
            );
        }
        _ => {}
    }

    Ok(())
}
