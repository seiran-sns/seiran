-- 退会済みユーザーのメールアドレスを、ほかのユーザーが使えるようにする。
-- メールアドレスの一意性は名簿（local_email_claims）の主キーが担う。users.email の UNIQUE は
-- 退会済みの行（アドレスをそのまま残す）まで巻き込んでしまうので外す。
ALTER TABLE users DROP CONSTRAINT IF EXISTS users_email_key;
DROP INDEX IF EXISTS users_email_key;

-- すでに退会しているユーザーのメールアドレスを名簿から外す。
DELETE FROM local_email_claims c
USING actors a
WHERE a.user_id = c.user_id
  AND a.actor_type = 'local'
  AND a.withdrawn_at IS NOT NULL;
