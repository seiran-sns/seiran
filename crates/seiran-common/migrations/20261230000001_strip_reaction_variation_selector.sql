-- リアクションの Unicode 絵文字から異体字セレクタ（U+FE0F）を除く。保存時の正規化
-- （normalize_reaction_content）と同じ規則で、ZWJ（U+200D）で結合した絵文字はそのまま残す。
-- 1人1投稿1リアクションなので、書き換えで一意制約に当たることは無い。
UPDATE reactions
SET content = replace(content, chr(65039), '')
WHERE position(chr(65039) IN content) > 0 AND position(chr(8205) IN content) = 0;

-- 通知は、いいねかどうかをリアクションの内容で判定する。
UPDATE notifications
SET reaction = replace(reaction, chr(65039), '')
WHERE position(chr(65039) IN reaction) > 0 AND position(chr(8205) IN reaction) = 0;
