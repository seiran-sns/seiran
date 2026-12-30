//! Jetstream の接続が無言で止まったことの検知（投稿・いいね用とブロック監視用で共用）。
//!
//! 止まり方は2種類ある。
//! - 接続が死んでいる: 相手が消えても、受信を待っているだけの側には何も起きない。こちらから
//!   送れば気づけるが、OS が諦めるまで十数分かかる。ping を送り、応答の途絶えで判断する。
//! - 接続は生きているがイベントが届かない: ping には応答があるので、イベントが長く途絶えたら
//!   繋ぎ直す。本当に静かなだけでも、cursor の続きから読むので害は無い。

use std::time::Duration;

use tokio::net::TcpStream;
use tokio::time::{Instant, Interval, MissedTickBehavior};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

const PING_INTERVAL: Duration = Duration::from_secs(30);
/// 何も（ping の応答も）受信しない状態がこれだけ続いたら、接続が死んだとみなす。
const DEAD_AFTER: Duration = Duration::from_secs(75);
/// イベントがこれだけ途絶えたら、接続が生きていても繋ぎ直す。
const STALLED_AFTER: Duration = Duration::from_secs(10 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// 接続がこれだけ続いた後の切断なら、再接続の待ち時間を最短に戻す。
const STABLE_AFTER: Duration = Duration::from_secs(60);
const MIN_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(120);

pub type JetstreamSocket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub async fn connect(url: &str) -> Result<JetstreamSocket, String> {
    match tokio::time::timeout(CONNECT_TIMEOUT, connect_async(url)).await {
        Ok(Ok((socket, _))) => Ok(socket),
        Ok(Err(e)) => Err(format!("WebSocket 接続失敗: {}", e)),
        Err(_) => Err(format!(
            "WebSocket 接続失敗: {}秒以内に確立できません",
            CONNECT_TIMEOUT.as_secs()
        )),
    }
}

/// 受信の途絶えを見張る。受信ループの `select!` は `biased` にして、`tick` を受信より後に
/// 置くこと（1件の処理に時間がかかった後、届いているメッセージを読む前に途絶えたと判断して
/// しまうのを防ぐ）。
pub struct Heartbeat {
    ticker: Interval,
    last_received: Instant,
    last_event: Instant,
}

impl Heartbeat {
    pub fn start() -> Self {
        let now = Instant::now();
        let mut ticker = tokio::time::interval_at(now + PING_INTERVAL, PING_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Self {
            ticker,
            last_received: now,
            last_event: now,
        }
    }

    /// 何かを受信した。`is_event` はイベント（ping・pong 以外）か。
    pub fn received(&mut self, is_event: bool) {
        self.last_received = Instant::now();
        if is_event {
            self.last_event = self.last_received;
        }
    }

    /// 次に確かめる時刻まで待つ。`Ok` なら ping を送る。`Err` なら繋ぎ直す。
    pub async fn tick(&mut self) -> Result<(), String> {
        self.ticker.tick().await;
        if self.last_received.elapsed() >= DEAD_AFTER {
            return Err(format!(
                "{}秒間応答が無いため、接続が切れたとみなします",
                self.last_received.elapsed().as_secs()
            ));
        }
        if self.last_event.elapsed() >= STALLED_AFTER {
            return Err(format!(
                "{}秒間イベントが届かないため、繋ぎ直します",
                self.last_event.elapsed().as_secs()
            ));
        }
        Ok(())
    }
}

/// 再接続の待ち時間（失敗が続くほど延ばす）。
pub struct Backoff {
    next: Duration,
}

impl Backoff {
    pub fn new() -> Self {
        Self { next: MIN_BACKOFF }
    }

    pub fn reset(&mut self) {
        self.next = MIN_BACKOFF;
    }

    /// `started_at` に始めた接続が切れた後の待ち時間。
    pub fn after_failure(&mut self, started_at: Instant) -> Duration {
        if started_at.elapsed() >= STABLE_AFTER {
            self.reset();
        }
        let wait = self.next;
        self.next = (self.next * 2).min(MAX_BACKOFF);
        wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Err` になるまでの時間。`answers_ping` なら ping のたびに応答だけを受信する。
    async fn time_until_reconnect(answers_ping: bool) -> Duration {
        let start = Instant::now();
        let mut heartbeat = Heartbeat::start();
        while heartbeat.tick().await.is_ok() {
            if answers_ping {
                heartbeat.received(false);
            }
        }
        start.elapsed()
    }

    #[tokio::test(start_paused = true)]
    async fn dead_connection_is_detected_within_two_minutes() {
        assert!(time_until_reconnect(false).await <= Duration::from_secs(120));
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_connection_is_detected_even_if_it_answers_ping() {
        let elapsed = time_until_reconnect(true).await;
        assert!(elapsed >= STALLED_AFTER);
        assert!(elapsed <= STALLED_AFTER + PING_INTERVAL);
    }

    #[tokio::test(start_paused = true)]
    async fn connection_receiving_events_is_kept() {
        let mut heartbeat = Heartbeat::start();
        for _ in 0..100 {
            assert!(heartbeat.tick().await.is_ok());
            heartbeat.received(true);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn backoff_grows_and_resets_after_a_stable_connection() {
        let mut backoff = Backoff::new();
        assert_eq!(backoff.after_failure(Instant::now()).as_secs(), 2);
        assert_eq!(backoff.after_failure(Instant::now()).as_secs(), 4);
        let started_at = Instant::now();
        tokio::time::advance(STABLE_AFTER).await;
        assert_eq!(backoff.after_failure(started_at).as_secs(), 2);
    }
}
