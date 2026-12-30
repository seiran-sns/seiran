//! いまアクセス中のローカルユーザーの記録。API へのアクセスと WebSocket 接続のたびに期限つきの
//! 印を付け、期限が切れたら「アクセスしていない」とみなす。Bsky の通知を確かめる間隔を決めるのに
//! 使う（`seiran-atp-repo::bsky_notification_poll`）。
//!
//! 印を付けるのは api ロール、読むのは firehose ロールなので、`REDIS_URL` があれば Redis に置く。
//! 無ければプロセス内に持つ（`all` を1つだけ動かす構成）。消えても、次のアクセスで付き直すまで
//! 間隔が延びるだけなので、DB には書かない。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use redis::aio::ConnectionManager;

const KEY_PREFIX: &str = "seiran:presence:";
/// 印の期限。通知を確かめる間隔（20秒）より長くして、確認が少し遅れても、間隔の中の
/// アクセスを見落とさないようにする。
const TTL: Duration = Duration::from_secs(30);
/// WebSocket の接続中に印を付け直す間隔。
const HOLD_INTERVAL: Duration = Duration::from_secs(10);
/// プロセス内の記録がこの件数を超えたら、期限切れをまとめて捨てる。
const LOCAL_SWEEP_LEN: usize = 1_000;

enum Store {
    Redis(ConnectionManager),
    Local(Mutex<HashMap<i64, Instant>>),
}

pub struct Presence {
    store: Store,
    ttl: Duration,
}

impl Presence {
    pub async fn connect(client: Option<&redis::Client>) -> Result<Self, redis::RedisError> {
        match client {
            Some(c) => Ok(Self {
                store: Store::Redis(ConnectionManager::new(c.clone()).await?),
                ttl: TTL,
            }),
            None => Ok(Self::local()),
        }
    }

    pub fn local() -> Self {
        Self::local_with_ttl(TTL)
    }

    fn local_with_ttl(ttl: Duration) -> Self {
        Self {
            store: Store::Local(Mutex::new(HashMap::new())),
            ttl,
        }
    }

    /// アクセス中の印を付ける。呼び出し元（API の応答）を待たせないよう、Redis への書き込みは
    /// 裏で行う。
    pub fn touch(&self, actor_id: i64) {
        match &self.store {
            Store::Redis(conn) => {
                let mut conn = conn.clone();
                let ttl_ms = self.ttl.as_millis() as u64;
                tokio::spawn(async move {
                    let set: Result<(), redis::RedisError> = redis::cmd("SET")
                        .arg(format!("{KEY_PREFIX}{actor_id}"))
                        .arg(1)
                        .arg("PX")
                        .arg(ttl_ms)
                        .query_async(&mut conn)
                        .await;
                    if let Err(e) = set {
                        tracing::warn!("[presence] 記録に失敗: {}", e);
                    }
                });
            }
            Store::Local(until) => {
                let now = Instant::now();
                let mut until = until.lock().unwrap_or_else(|e| e.into_inner());
                if until.len() > LOCAL_SWEEP_LEN {
                    until.retain(|_, t| *t > now);
                }
                until.insert(actor_id, now + self.ttl);
            }
        }
    }

    /// 戻り値を持っている間、印を付け続ける（WebSocket の接続中）。
    pub fn hold(self: &Arc<Self>, actor_id: i64) -> PresenceHold {
        let presence = Arc::clone(self);
        let task = tokio::spawn(async move {
            let mut ticker = tokio::time::interval(HOLD_INTERVAL);
            loop {
                ticker.tick().await;
                presence.touch(actor_id);
            }
        });
        PresenceHold { task }
    }

    /// `actor_ids` のうち、アクセス中のもの。
    pub async fn present_among(
        &self,
        actor_ids: &[i64],
    ) -> Result<HashSet<i64>, redis::RedisError> {
        if actor_ids.is_empty() {
            return Ok(HashSet::new());
        }
        match &self.store {
            Store::Redis(conn) => {
                let mut conn = conn.clone();
                let mut cmd = redis::cmd("MGET");
                for id in actor_ids {
                    cmd.arg(format!("{KEY_PREFIX}{id}"));
                }
                let marks: Vec<Option<String>> = cmd.query_async(&mut conn).await?;
                Ok(actor_ids
                    .iter()
                    .zip(marks)
                    .filter_map(|(id, mark)| mark.map(|_| *id))
                    .collect())
            }
            Store::Local(until) => {
                let now = Instant::now();
                let until = until.lock().unwrap_or_else(|e| e.into_inner());
                Ok(actor_ids
                    .iter()
                    .copied()
                    .filter(|id| until.get(id).is_some_and(|t| *t > now))
                    .collect())
            }
        }
    }
}

/// `Presence::hold` の戻り値。
pub struct PresenceHold {
    task: tokio::task::JoinHandle<()>,
}

impl Drop for PresenceHold {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn touched_actor_is_present_until_ttl() {
        let presence = Presence::local_with_ttl(Duration::from_millis(50));
        presence.touch(1);
        assert_eq!(
            presence.present_among(&[1, 2]).await.unwrap(),
            HashSet::from([1])
        );
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(presence.present_among(&[1, 2]).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn hold_marks_while_connected() {
        let presence = Arc::new(Presence::local_with_ttl(Duration::from_millis(50)));
        let hold = presence.hold(7);
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(presence.present_among(&[7]).await.unwrap().contains(&7));
        drop(hold);
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(presence.present_among(&[7]).await.unwrap().is_empty());
    }
}
