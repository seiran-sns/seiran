-- AppView の通知一覧（app.bsky.notification.listNotifications）のポーリングの進み具合。

-- ローカルユーザーごとの、取り切った時点での最新の通知の時刻。行が無ければ最後まで遡る。
CREATE TABLE bsky_notification_polls (
    actor_id        BIGINT PRIMARY KEY REFERENCES actors(id) ON DELETE CASCADE,
    last_indexed_at TIMESTAMPTZ NOT NULL
);

-- ジョブに積んだ通知。通知一覧の時刻は createdAt と取り込み時刻の早い方なので、古い日付の
-- レコードは後から奥に入る。時刻だけでは処理済みか判定できない。
CREATE TABLE bsky_notifications_seen (
    actor_id BIGINT NOT NULL REFERENCES actors(id) ON DELETE CASCADE,
    at_uri   TEXT   NOT NULL,
    PRIMARY KEY (actor_id, at_uri)
);
