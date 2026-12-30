//! AppView の通知一覧（`app.bsky.notification.listNotifications`）のポーリング。
//!
//! Jetstream は発行者の DID でしか絞り込めないので、ローカルからフォローされていない相手からの
//! 返信・引用・メンション・いいね・リポストは届かない。ローカルユーザー本人として通知一覧を
//! 取り、見つけたものを `Job::BskyNotificationProcess` に積む。
//!
//! 一覧は `indexedAt` の降順で、`indexedAt` は `createdAt` と AppView の取り込み時刻の早い方。
//! 古い日付のレコードは後から奥に入るので、処理済みかどうかは時刻ではなく URI で判定する。
//! 時刻は、どこまで遡れば十分かを決めるのにだけ使う。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value as JsonValue;
use sqlx::PgPool;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio::time::Instant;

use seiran_common::atp::{appview_base_url, sign_service_auth_jwt};
use seiran_common::presence::Presence;
use seiran_common::repository::bsky_notification_poll::{self as repo, PollAccount};
use seiran_common::traits::JobQueue;
use seiran_common::{CancellationToken, Job, job_priority};

const APPVIEW_AUD: &str = "did:web:api.bsky.app";
const METHOD: &str = "app.bsky.notification.listNotifications";
/// 取り込む通知の種類。フォローは `bsky_follower_poll` が扱う。
const REASONS: [&str; 5] = ["reply", "quote", "mention", "like", "repost"];
const PAGE_LIMIT: usize = 100;

/// 対象者を選ぶ間隔（平均）。
const TICK: Duration = Duration::from_secs(4);
/// アクセス中のユーザーの組の数。`TICK` × 5 = 20秒ごとに確かめる。
const ACTIVE_GROUPS: i64 = 5;
/// 全ユーザーの組の数。`TICK` × 300 = 20分ごとに確かめる。`ACTIVE_GROUPS` の倍数なので、
/// こちらの番に当たるユーザーは必ず `ACTIVE_GROUPS` の番にも当たっている。
const ALL_GROUPS: i64 = 300;
/// 前回の最新の通知より、これだけ古い通知に出会うまで遡る。
const OVERLAP: chrono::Duration = chrono::Duration::minutes(10);
/// 対象者の一覧を DB から取り直す間隔。登録・凍結・退会等はこの間隔で反映される。
const ACCOUNTS_REFRESH: Duration = Duration::from_secs(60);
/// 積み終えた URI をユーザーごとにメモリへ覚えておく件数。毎回読む最新の1ページが収まればよい。
const RECENT_URIS: usize = PAGE_LIMIT * 2;
/// 同時に取得するユーザー数の上限。AppView は制限の値を公開していないので、`429` のログ
/// （`[BskyNotificationPoll] 429`）を見て調整する。
const MAX_CONCURRENT: usize = 16;
/// 1回の取得で遡るページ数の安全上限（AppView の応答の不具合で終わらなくなるのを防ぐ）。
const MAX_PAGES: usize = 1000;
/// `429` に `Retry-After` が無いときに待つ時間。
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(60);
/// `Retry-After` に従う上限（異常に長い値で止まり続けないようにする）。
const MAX_RETRY_AFTER: Duration = Duration::from_secs(15 * 60);
/// 同じページでこの回数続けて `429` を返されたら、その回は諦める。
const MAX_RATE_LIMITED: u32 = 5;
/// これより新しい通知は、過去の通知の遡りより先に処理する。
const FRESH: chrono::Duration = chrono::Duration::hours(1);

/// ポーリングを常駐実行する。止めるときは取得中のものを待たずに打ち切る（取り切るまで進み具合を
/// 記録しないので、次に担当するプロセスが同じところからやり直す）。
pub async fn run(
    pool: PgPool,
    http: Arc<reqwest::Client>,
    job_queue: Arc<dyn JobQueue>,
    presence: Arc<Presence>,
    stop: CancellationToken,
) {
    let poller = Arc::new(Poller {
        pool,
        http,
        job_queue,
        in_flight: Mutex::new(HashSet::new()),
        progress: Mutex::new(HashMap::new()),
        permits: Semaphore::new(MAX_CONCURRENT),
        paused_until: Mutex::new(None),
    });
    // 時刻から番号を求めると、発火が遅れたときに番号が飛び、その組は次の番まで20分待つことに
    // なる。1ずつ進めれば全体が後ろへずれるだけで済む。始まりだけを時刻から決めるのは、0から
    // 始めると、再起動が続いたときに番号の大きい組へ番が回らないため。
    let mut slot = Utc::now().timestamp() / TICK.as_secs() as i64;
    let mut ticker = tokio::time::interval(TICK);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut polls = JoinSet::new();
    let mut accounts = AccountList::default();
    loop {
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = ticker.tick() => {}
        }
        while polls.try_join_next().is_some() {}
        accounts.refresh_if_stale(&poller.pool).await;
        for account in due_accounts(&accounts.rows, &presence, slot).await {
            polls.spawn(Arc::clone(&poller).poll_account(account));
        }
        slot += 1;
    }
}

/// 対象者の一覧。4秒ごとに DB を引かないよう、メモリに持つ。
#[derive(Default)]
struct AccountList {
    rows: Vec<Arc<PollAccount>>,
    loaded_at: Option<Instant>,
}

impl AccountList {
    async fn refresh_if_stale(&mut self, pool: &PgPool) {
        if self
            .loaded_at
            .is_some_and(|at| at.elapsed() < ACCOUNTS_REFRESH)
        {
            return;
        }
        match repo::accounts(pool).await {
            Ok(rows) => {
                self.rows = rows.into_iter().map(Arc::new).collect();
                self.loaded_at = Some(Instant::now());
            }
            Err(e) => tracing::error!("[BskyNotificationPoll] 対象ユーザー取得失敗: {}", e),
        }
    }
}

/// `slot` の番に確かめるユーザー。
async fn due_accounts(
    accounts: &[Arc<PollAccount>],
    presence: &Presence,
    slot: i64,
) -> Vec<Arc<PollAccount>> {
    let candidates: Vec<i64> = accounts
        .iter()
        .map(|a| a.actor_id)
        .filter(|id| is_due(*id, slot, true))
        .collect();
    let present = presence
        .present_among(&candidates)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(
                "[BskyNotificationPoll] アクセス中のユーザーの取得失敗: {}",
                e
            );
            HashSet::new()
        });
    accounts
        .iter()
        .filter(|a| is_due(a.actor_id, slot, present.contains(&a.actor_id)))
        .cloned()
        .collect()
}

fn is_due(actor_id: i64, slot: i64, is_present: bool) -> bool {
    let matches = |groups: i64| actor_id.rem_euclid(groups) == slot.rem_euclid(groups);
    (is_present && matches(ACTIVE_GROUPS)) || matches(ALL_GROUPS)
}

/// ユーザーごとの進み具合。DB に記録したものの写しで、書くのは担当のプロセスだけなので、担当に
/// なった後は DB を読み直さずに済む（担当が替わると `Poller` ごと作り直す）。
#[derive(Debug, Clone, Default)]
struct Progress {
    last_indexed_at: Option<DateTime<Utc>>,
    /// 直近に積み終えたか、処理済みと確かめた URI。
    recent: HashSet<String>,
}

struct Poller {
    pool: PgPool,
    http: Arc<reqwest::Client>,
    job_queue: Arc<dyn JobQueue>,
    /// 取得中のユーザー。終わるまで次の取得を始めない。
    in_flight: Mutex<HashSet<i64>>,
    progress: Mutex<HashMap<i64, Progress>>,
    permits: Semaphore,
    /// AppView に `429` を返されたとき、再開してよい時刻。
    paused_until: Mutex<Option<Instant>>,
}

impl Poller {
    async fn poll_account(self: Arc<Self>, account: Arc<PollAccount>) {
        let actor_id = account.actor_id;
        if !self.lock_in_flight().insert(actor_id) {
            return;
        }
        if let Err(e) = self.poll(&account).await {
            // DID が PLC で無効（テスト用アカウント等）なときも失敗し続けるので warn に留める。
            tracing::warn!("[BskyNotificationPoll] actor_id={}: {}", actor_id, e);
        }
        self.lock_in_flight().remove(&actor_id);
    }

    fn lock_in_flight(&self) -> std::sync::MutexGuard<'_, HashSet<i64>> {
        self.in_flight.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_progress(&self) -> std::sync::MutexGuard<'_, HashMap<i64, Progress>> {
        self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// AppView のレート制限で休んでいる間、再開してよい時刻まで待つ。待つ間に別の取得が
    /// 休みを延ばすことがあるので、明けるまで確かめ直す。
    async fn wait_while_paused(&self) {
        loop {
            let until = *self.paused_until.lock().unwrap_or_else(|e| e.into_inner());
            match until {
                Some(until) if until > Instant::now() => tokio::time::sleep_until(until).await,
                _ => return,
            }
        }
    }

    /// 全ユーザーの取得を `wait` だけ休む（制限は接続元の単位で掛かりうるため）。
    fn pause(&self, wait: Duration) {
        let until = Instant::now() + wait;
        let mut paused = self.paused_until.lock().unwrap_or_else(|e| e.into_inner());
        *paused = (*paused).max(Some(until));
    }

    async fn poll(&self, account: &PollAccount) -> Result<(), String> {
        let _permit = self.permits.acquire().await.map_err(|e| e.to_string())?;
        let progress = self
            .lock_progress()
            .get(&account.actor_id)
            .cloned()
            .unwrap_or_else(|| Progress {
                last_indexed_at: account.last_indexed_at,
                recent: HashSet::new(),
            });
        let fetched = self.fetch_all(account, progress.last_indexed_at).await?;
        let Some(newest) = fetched.iter().map(|n| n.indexed_at).max() else {
            return Ok(());
        };
        let recent: HashSet<String> = fetched
            .iter()
            .take(RECENT_URIS)
            .map(|n| n.uri.clone())
            .collect();
        // 前回から変わりが無ければ（ほとんどの回がそう）、DB に触れずに終わる。
        let unknown: Vec<String> = fetched
            .iter()
            .filter(|n| !progress.recent.contains(&n.uri))
            .map(|n| n.uri.clone())
            .collect();
        let unseen: HashSet<String> = if unknown.is_empty() {
            HashSet::new()
        } else {
            repo::unseen(&self.pool, account.actor_id, &unknown)
                .await
                .map_err(|e| format!("処理済みの照合失敗: {}", e))?
                .into_iter()
                .collect()
        };
        // 積む→処理済みに記録→時刻を進める、の順にする。途中で落ちても、同じ通知をもう一度
        // 積むだけで済み（ジョブは冪等）、取りこぼさない。
        let fetched_count = fetched.len();
        let mut queued = Vec::new();
        let mut by_reason: BTreeMap<String, usize> = BTreeMap::new();
        // 一覧は新しい順なので、古い順に積む。
        for notification in fetched.into_iter().rev() {
            if !unseen.contains(&notification.uri) {
                continue;
            }
            let priority = if Utc::now() - notification.indexed_at < FRESH {
                job_priority::NORMAL
            } else {
                job_priority::LOW
            };
            queued.push(notification.uri.clone());
            *by_reason.entry(notification.reason).or_default() += 1;
            self.job_queue
                .enqueue(
                    Job::BskyNotificationProcess {
                        author_did: notification.author.did,
                        at_uri: notification.uri,
                        cid: notification.cid,
                        record: notification.record,
                        silent: notification.indexed_at < account.account_created_at,
                    },
                    priority,
                )
                .await
                .map_err(|e| format!("ジョブの投入失敗: {}", e))?;
        }
        if !queued.is_empty() {
            tracing::info!(
                "[BskyNotificationPoll] actor_id={}{}: {}件を取得し、未処理の{}件を積みました {:?}",
                account.actor_id,
                if progress.last_indexed_at.is_none() {
                    "（初回）"
                } else {
                    ""
                },
                fetched_count,
                queued.len(),
                by_reason
            );
            repo::mark_seen(&self.pool, account.actor_id, &queued)
                .await
                .map_err(|e| format!("処理済みの記録失敗: {}", e))?;
        }
        if progress.last_indexed_at.is_none_or(|last| newest > last) {
            repo::advance(&self.pool, account.actor_id, newest)
                .await
                .map_err(|e| format!("進み具合の記録失敗: {}", e))?;
        }
        self.lock_progress().insert(
            account.actor_id,
            Progress {
                last_indexed_at: progress.last_indexed_at.max(Some(newest)),
                recent,
            },
        );
        Ok(())
    }

    /// 前回の最新の通知より `OVERLAP` 以上古い通知に出会うまで（初回は最後まで）取得する。
    /// 新しい順で、同じ URI は1件にまとめる。
    async fn fetch_all(
        &self,
        account: &PollAccount,
        last_indexed_at: Option<DateTime<Utc>>,
    ) -> Result<Vec<Notification>, String> {
        let until = last_indexed_at.map(|last| last - OVERLAP);
        let mut all = Vec::new();
        let mut seen = HashSet::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let page = self.fetch_page(account, cursor.as_deref()).await?;
            let reached = page
                .notifications
                .iter()
                .any(|n| until.is_some_and(|until| n.indexed_at < until));
            all.extend(
                page.notifications
                    .into_iter()
                    .filter(|n| seen.insert(n.uri.clone())),
            );
            // 種類やミュートによる絞り込みは AppView がページを切った後に行うので、件数が
            // 少なくても（0件でも）続きがありうる。終わりは cursor の有無で判定する。
            let Some(next) = page.cursor.filter(|_| !reached) else {
                return Ok(all);
            };
            cursor = Some(next_cursor(cursor.as_deref(), next));
        }
        tracing::warn!(
            "[BskyNotificationPoll] actor_id={}: {}ページで打ち切りました",
            account.actor_id,
            MAX_PAGES
        );
        Ok(all)
    }

    /// 1ページ取得する。レート制限に当たったら、休んでから同じページを取り直す（そのユーザーの
    /// 回を捨てると、長い遡りが最初のページからやり直しになるため）。
    async fn fetch_page(
        &self,
        account: &PollAccount,
        cursor: Option<&str>,
    ) -> Result<Page, String> {
        for _ in 0..MAX_RATE_LIMITED {
            self.wait_while_paused().await;
            // JWT の期限は60秒なので、待った後に作る。
            let jwt =
                sign_service_auth_jwt(&account.signing_key_pem, &account.did, APPVIEW_AUD, METHOD)
                    .map_err(|e| e.to_string())?;
            let resp = self
                .http
                .get(page_url(&appview_base_url(), cursor))
                .bearer_auth(jwt)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
                let retry_after = resp
                    .headers()
                    .get(reqwest::header::RETRY_AFTER)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse().ok());
                let wait = retry_after
                    .map_or(DEFAULT_RETRY_AFTER, Duration::from_secs)
                    .min(MAX_RETRY_AFTER);
                tracing::warn!(
                    "[BskyNotificationPoll] 429 actor_id={} 同時取得数={} Retry-After={:?}: 全員の取得を{}秒休みます",
                    account.actor_id,
                    MAX_CONCURRENT - self.permits.available_permits(),
                    retry_after,
                    wait.as_secs()
                );
                self.pause(wait);
                continue;
            }
            if !resp.status().is_success() {
                return Err(format!("listNotifications 失敗 status={}", resp.status()));
            }
            let raw: RawPage = resp.json().await.map_err(|e| e.to_string())?;
            return Ok(Page::from(raw));
        }
        Err(format!(
            "レート制限が{}回続いたため、次の番に回します",
            MAX_RATE_LIMITED
        ))
    }
}

fn page_url(base: &str, cursor: Option<&str>) -> String {
    let mut url = format!("{base}/xrpc/{METHOD}?limit={PAGE_LIMIT}");
    for reason in REASONS {
        url.push_str("&reasons=");
        url.push_str(reason);
    }
    if let Some(cursor) = cursor {
        url.push_str("&cursor=");
        url.push_str(&urlencoding::encode(cursor));
    }
    url
}

/// 次のページの `cursor`。AppView の `cursor` は時刻だけで「これより前」を意味するので、そのまま
/// 使うと、ページの境目と同じ時刻の残りが飛ばされる。1ミリ秒だけ新しくして重ねて読む。
/// 重ねると前に進まなくなるとき（同じ時刻の通知だけで1ページが埋まった）と、時刻として読めない
/// ときは、返された値のまま使う。
fn next_cursor(current: Option<&str>, returned: String) -> String {
    let Ok(at) = DateTime::parse_from_rfc3339(&returned) else {
        return returned;
    };
    let overlapped = (at.with_timezone(&Utc) + chrono::Duration::milliseconds(1))
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    if current == Some(overlapped.as_str()) {
        returned
    } else {
        overlapped
    }
}

#[derive(Debug, Deserialize)]
struct RawPage {
    #[serde(default)]
    notifications: Vec<JsonValue>,
    cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Notification {
    uri: String,
    cid: String,
    author: NotificationAuthor,
    record: JsonValue,
    reason: String,
    indexed_at: DateTime<Utc>,
}

#[derive(Debug, Deserialize)]
struct NotificationAuthor {
    did: String,
}

struct Page {
    notifications: Vec<Notification>,
    cursor: Option<String>,
}

impl From<RawPage> for Page {
    /// 読めない通知は飛ばす（1件のために、そのユーザーの取得が進まなくなるのを防ぐ）。
    fn from(raw: RawPage) -> Self {
        Self {
            notifications: raw
                .notifications
                .into_iter()
                .filter_map(|n| match serde_json::from_value(n) {
                    Ok(n) => Some(n),
                    Err(e) => {
                        tracing::warn!("[BskyNotificationPoll] 読めない通知を飛ばします: {}", e);
                        None
                    }
                })
                .collect(),
            cursor: raw.cursor,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn paused_poller_waits_until_the_longest_pause_ends() {
        let poller = Poller {
            pool: PgPool::connect_lazy("postgres://unused").unwrap(),
            http: Arc::new(reqwest::Client::new()),
            job_queue: Arc::new(seiran_common::queue::InMemoryJobQueue::new()),
            in_flight: Mutex::new(HashSet::new()),
            progress: Mutex::new(HashMap::new()),
            permits: Semaphore::new(1),
            paused_until: Mutex::new(None),
        };
        let start = Instant::now();
        poller.wait_while_paused().await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        poller.pause(Duration::from_secs(60));
        poller.pause(Duration::from_secs(5));
        poller.wait_while_paused().await;
        assert!(start.elapsed() >= Duration::from_secs(60));
    }

    #[test]
    fn present_users_are_due_every_5_slots_and_others_every_300() {
        let id = 116_916_636_236_840_960;
        let due = |present| (0..600).filter(|s| is_due(id, *s, present)).count();
        assert_eq!(due(true), 120);
        assert_eq!(due(false), 2);
    }

    #[test]
    fn low_frequency_slot_is_always_among_the_candidates() {
        // 候補は ACTIVE_GROUPS の番に当たるユーザーだけなので、倍数でないと漏れる。
        assert_eq!(ALL_GROUPS % ACTIVE_GROUPS, 0);
    }

    #[test]
    fn next_cursor_overlaps_by_one_millisecond() {
        assert_eq!(
            next_cursor(None, "2026-11-21T01:42:39.836Z".into()),
            "2026-11-21T01:42:39.837Z"
        );
    }

    #[test]
    fn next_cursor_moves_on_when_one_page_shares_a_timestamp() {
        assert_eq!(
            next_cursor(
                Some("2026-11-21T01:42:39.837Z"),
                "2026-11-21T01:42:39.836Z".into()
            ),
            "2026-11-21T01:42:39.836Z"
        );
        assert_eq!(next_cursor(None, "opaque".into()), "opaque");
    }

    #[test]
    fn unreadable_notifications_are_skipped() {
        let page = Page::from(RawPage {
            notifications: vec![
                serde_json::json!({"uri": "at://x"}),
                serde_json::json!({
                    "uri": "at://did:plc:a/app.bsky.feed.like/1",
                    "cid": "bafy",
                    "author": {"did": "did:plc:a", "handle": "a.test"},
                    "record": {},
                    "reason": "like",
                    "indexedAt": "2026-11-21T01:42:39.836Z",
                }),
            ],
            cursor: None,
        });
        assert_eq!(page.notifications.len(), 1);
        assert_eq!(page.notifications[0].author.did, "did:plc:a");
    }
}
