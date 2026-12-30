-- 連携アプリが自由な文面で送る通知（Misskey の notifications/create、type = 'app'）の中身。
-- 他の種別では NULL。
ALTER TABLE notifications
    ADD COLUMN app_body   TEXT,
    ADD COLUMN app_header TEXT,
    ADD COLUMN app_icon   TEXT;
