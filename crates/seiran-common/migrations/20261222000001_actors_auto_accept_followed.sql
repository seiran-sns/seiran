-- フォロー承認制の補助設定「フォロー中ユーザーからのフォロー申請は自動承認」。
-- 無停止更新の間は、この列を知らない古い版が actors への INSERT を続ける。DEFAULT が無いと
-- その INSERT が NOT NULL 違反で失敗するので、DEFAULT を必ず残す。
ALTER TABLE actors ADD COLUMN auto_accept_followed BOOLEAN NOT NULL DEFAULT false;
