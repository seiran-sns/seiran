# データベース設計

対象読者: DB スキーマに触れる開発者。正確な DDL は `crates/seiran-common/migrations/` が正で、ここには設計判断とテーブル間の関係だけを書く。

マイグレーションは `cargo sqlx migrate run` で適用する（`psql -f` で流さない。理由は `CLAUDE.md`）。

## 1. 全体設計思想

ローカル・ActivityPub・AT Protocol の3つの世界のアクター・投稿・フォロー関係を、1つのテーブルに統一して格納する。`actors`/`posts`/`follows`/`lists`/`list_members` はプロトコル固有の識別子（`ap_uri`/`ap_object_id`/`at_did`/`at_uri`/`at_rkey` 等）を NULL 許容の列として併存させ、プロトコル別のテーブルに分けない。

ID の採番は2系統:
- **アプリ側 Snowflake**（`generate_snowflake_id()`、タイムスタンプ内包の BIGINT）: `actors`/`posts`/`media_files`/`custom_emojis`/`notifications`/`reactions`/`lists`/`email_verifications`/`email_changes`/`password_resets` 等。`posts.id` はタイムラインの並び順そのもの（`docs/concept.md` の「統一ポストID」）。
- **DB 側 `GENERATED ALWAYS AS IDENTITY`**: `users`/`follows`/`storage_providers`/`list_members`/`pinned_posts`。順序に意味の無い補助テーブル。

## 2. テーブル一覧

| テーブル | 役割 |
|---|---|
| `users` | ローカルアカウント（メール/パスワード、ロール） |
| `actors` | ローカル/リモート（Fedi・Bsky・ブリッジ）を統一するアクター |
| `posts` | 投稿・リプライ・リポスト・引用 |
| `post_versions` | 編集された投稿の編集前の内容 |
| `reactions` | 絵文字/いいねリアクション |
| `dm_bsky_reactions` / `dm_hidden_messages` | Bsky 宛 DM 専用のリアクション・個人非表示フラグ |
| `follows` | フォロー関係（申請中/成立） |
| `remote_follow_snapshots` | リモート Fedi アクターの followers/following 全件のキャッシュ（`follows` とは独立） |
| `follow_import_requests` / `follow_import_items` | フォローインポートの実行単位と対象ごとの状態 |
| `blocks` / `mutes` / `repost_mutes` | ブロック（Bsky 準拠）・ミュート・リポストミュート |
| `notifications` | 通知 |
| `media_files` / `post_attachments` | メディア実体と投稿との中間テーブル |
| `drive_file_sensitivity` | Misskey 互換 API でドライブのファイルに付けた NSFW 指定（投稿時に添付へ写すための預け先） |
| `custom_emojis` / `remote_emojis` | ローカルのカスタム絵文字、AP 受信で見つけたリモート絵文字のカタログ |
| `emoji_import_requests` / `emoji_import_items` | 絵文字インポート（Misskey 形式 ZIP）の実行単位と絵文字ごとの状態 |
| `fediverse_relays` | 参加する Fediverse リレー |
| `denied_hosts` | 拒否サーバー（管理画面「サーバーブロック」） |
| `storage_providers` | S3 互換ストレージの設定 |
| `lists` / `list_members` | リスト（`app.bsky.graph.list` 相当） |
| `actor_also_known_as` | プロフィールの「別のアカウント」 |
| `pinned_posts` | ピン留め投稿 |
| `hashtags` / `post_hashtags` / `pinned_hashtags` | ハッシュタグ、ポストとの m:n、ホームへのピン留め |
| `post_recipients` / `dm_read_states` / `bsky_convo_links` | DM の宛先、既読カーソル、Bsky convoId の対応 |
| `bsky_notification_polls` / `bsky_notifications_seen` | AppView の通知一覧のポーリングの進み具合（ユーザーごとの最新の通知の時刻、ジョブに積み終えた通知の URI） |
| `atp_records` / `atp_blocks` / `atp_repo_events` | ATP の非 post レコード、MST のブロックストア、`subscribeRepos` のイベントログ |
| `atp_deferred_writes` | DID 転入の有効化まで積んでおく ATP への書き込み |
| `atp_self_settings_backfill` | self レコードのプライバシー設定を `actors` へまだ反映していない既存ローカルアクター |
| `post_record_blobs` / `post_record_blobs_backfill` | ローカル投稿の ATP レコードが参照する blob の `media_files` 行、その既存投稿分のバックフィル待ち |
| `atp_app_passwords` / `atp_refresh_tokens` / `atp_preferences` | ATP のアプリパスワード、refreshJwt の `jti`、クライアント設定 |
| `atp_oauth_requests` / `atp_oauth_sessions` | ATP OAuth の認可要求（PAR〜認可コード）と、承認済みクライアントのセッション |
| `at_migration_requests` / `at_migration_records` / `at_migration_blobs` / `at_migration_resume_tokens` | DID 転入の状態機械とステージング、再開リンク |
| `local_username_claims` / `local_email_claims` | ローカルアカウントのユーザー名・メールアドレスの名簿（重複判定、転入中の確保） |
| `pending_did_provisions` | 「DNS TXT 登録完了待ち」の新規ローカルアカウント（DID 発行前） |
| `site_settings` | サイト全体の Key-Value 設定（SMTP・Jetstream カーソル等） |
| `terms_of_service_agreements` | 利用規約同意の証跡（登録時に同意した場合のみ1行） |
| `instance_domain` | 自ホストドメインの確定値（1行、不変） |
| `remote_instance_meta` | リモートインスタンスの nodeinfo キャッシュ |
| `email_verifications` / `email_changes` / `password_resets` | 認証系のワンタイムトークン |
| `email_short_codes` | 二段階認証（Web ログイン・ATP セッション共通）・PLC 操作署名のメール6桁コード |
| `user_totp` / `user_totp_recovery_codes` / `totp_disable_requests` | TOTP |
| `user_trusted_devices` | 「このデバイスで二段階認証は不要」で二段階認証を省くデバイス |
| `user_passkeys` / `passkey_challenges` | パスキー |
| `user_oidc_links` / `oidc_flows` | 外部 OpenID Connect プロバイダ（Google）との紐付け、認可フローの一時状態 |
| `app_tokens` | MiAuth/Mastodon OAuth/設定画面で発行したアプリトークン |
| `oauth_apps` / `oauth_authorization_codes` | Mastodon 互換 OAuth・Misskey 旧来 app 認証フロー共用のクライアント登録・認可コード |
| `misskey_auth_sessions` | Misskey 旧来 app 認証フロー（`auth/session/generate`〜`userkey`）の認可セッション |
| `bookmarks` | Mastodon 互換 API のブックマーク |
| `auth_attempt_log` / `auth_ip_blocks` / `account_creation_log` / `user_contact_log` / `search_log` | レート制限 |
| `reports` / `report_comments` | 通報 |
| `scheduled_posts` | 予約投稿（投稿 API の本文と予約日時） |

## 3. 主要テーブルの設計判断

### レート制限（#223）

- `auth_attempt_log`: ログイン/TOTP の識別子・資格情報を keyed hash で記録する（平文は持たない）。拒否された行は `rejected` で IP ブロックの集計に使う。
- `auth_ip_blocks`: `INET` 主キーごとの遮断期限・理由。管理画面で一覧・個別解除する。
- `account_creation_log`: 同一IPからのアカウント作成時刻。登録処理の冒頭で `reserve_account_creation` が IP 単位のアドバイザリロック下で「窓内の件数が上限未満なら1行予約」し、登録に失敗したら `cancel_account_creation` で消す（成功した登録だけが残る）。数えてから（PLC 登録で数秒かかる）記録すると、並列の登録がすべて上限判定をすり抜けるため。
- `user_contact_log`: DM 以外のメンション・返信・引用の送信者と宛先。1時間内のユニーク宛先数に使う。
- `search_log`: 初回検索の時刻（ページングは記録しない）。
- `search_log`・`user_contact_log` の「数えて上限未満なら記録」はトランザクション内で actor 単位のアドバイザリロック（`pg_advisory_xact_lock(hashtextextended(<テーブル名>, actor_id))`、`rate_limit::lock_actor_rate_limit`）で直列化する。
- `users.last_login_success_at`: ブルートフォース判定の窓の起点（パスワードリセット時刻と新しい方）。
- 投稿数・フォロー数・リスト数/人数・予約投稿の保持数の制限は専用ログを持たず、`posts`/`follows`/`lists`/`list_members`/`scheduled_posts` を直接数える。

### `users.role`（ENUM `user_role`）

`quarantine` < `silence` < `user` < `emoji-editor` < `moderator` < `admin`。管理画面のトピック（ユーザー管理・サイト設定・ストレージ・絵文字・通報・リレー）ごとにロールで可否が決まり、フロントの `lib/roles.ts::getAdminTopics` とバックエンドの `require_admin`（admin）/`require_emoji_admin`（admin・moderator・emoji-editor）/`require_report_moderator`（admin・moderator）が対応する。`moderator` は「通報」（凍結・投稿削除・転送を含む）と「絵文字」、`emoji-editor` は「絵文字」だけ。`silence`・`quarantine` は `user` より制限されたロールで、投稿・働きかけの制限は `docs/architecture.md` の「制限ロール」を参照。

### `users` / `actors` の分離
「魂」（`users`、このサーバーの認証アカウント）と「肉体」（`actors`、各プロトコルでの登場人物）を分ける（`docs/concept.md`）。ローカルユーザーは基本的に1つの `actors` 行（AP/ATP 両方の識別子を持つ）に対応する。`actors.user_id` はローカル以外 NULL。

ローカルの `users` 行と `actors` 行は `repository::create_local_account` が1トランザクションで作る。別々に作ると、同名の同時登録で `actors` 側だけが一意制約に違反したとき actor の無い `users` 行が残り、そのメールアドレスで二度と登録もログインもできなくなる。一意制約違反は 409（`EMAIL_ALREADY_REGISTERED`/`USERNAME_TAKEN`）。

- `users.language_preference`: 表示言語（`SUPPORTED_DISPLAY_LANGUAGES` の8言語）。NULL は「自動」。
- `users.time_zone`: 最後にログイン（またはアカウント作成）したときのブラウザのタイムゾーン（IANA 名）。NULL は未記録（UTC として扱う）。日付だけで指定される条件（Mastodon 互換 API の検索語 `before:`・`after:`・`during:` 等）をその人の暦の日付として解釈するのに使う。Mastodon 互換クライアントはタイムゾーンを送らず、本家にも登録後に読み書きする API が無いので、Web 画面のログインごとにサーバー側へ記録しておく。フロントの `AuthContext.login()` が `POST /api/account/time-zone`（`{time_zone}`）で送り、名前はアプリ側の IANA データ（`chrono-tz`）で確かめ、知らない名前は記録せず 400（`INVALID_TIME_ZONE`）。日付と時刻の変換も同じデータでアプリ側で行い、DB には時刻（`TIMESTAMPTZ`）だけを渡す。
- `users.show_quick_reactions`: 投稿のボタンバーの下に、よく使う絵文字のワンタッチリアクションバーを出すか。`BOOLEAN NOT NULL DEFAULT TRUE`。使い方の好みなので端末をまたいで共有する。`GET /api/auth/me`・ログイン応答の `show_quick_reactions` で返し、`POST /api/account/quick-reactions`（`{show}`）で切り替える。
- `users.use_emoji_reactions`: 絵文字リアクションを使うか。オフなら投稿のボタンバーは❤️だけになり、付いたリアクション・ワンタッチリアクションバーも出さない（表示だけの設定で、送受信するリアクションは変わらない）。`BOOLEAN NOT NULL DEFAULT TRUE`。使い方の好みなので端末をまたいで共有する。`GET /api/auth/me`・ログイン応答の `use_emoji_reactions` で返し、`POST /api/account/emoji-reactions`（`{enabled}`）で切り替える。
- `users.hidden_guides`: 「今後は表示しない」を選んだ確認ガイドのキー（`seiran_common::guides::HIDEABLE_GUIDES`）。`TEXT[] NOT NULL DEFAULT '{}'`。端末をまたいで共有するため localStorage ではなく DB に持つ。`GET /api/auth/me`・ログイン応答の `hidden_guides` で返し、`POST /api/account/hidden-guides`（`{guide, hidden}`）で切り替える。
- `users.token_valid_after`: これより前に発行された JWT を一括失効させる基準時刻（NULL は制約なし）。

### `actors`

`actor_type`（ENUM `actor_type_enum`）: `local` / `remote_seiran` / `fedi` / `bsky` / `fedi_bridge_to_bsky` / `bsky_bridge_to_fedi`。

- **アバター・バナー**: ローカルは `avatar_media_id`/`banner_media_id`（`media_files` 参照）、リモートは `avatar_url`/`banner_url`（URL 直持ち）。表示時は `find_avatar_url`/`find_banner_url` が `media_id` 優先の COALESCE で解決する。リモートの値はプロフィール表示のたびに `Job::RemoteProfileRefresh` が更新する。バナーの代替生成は無い（無ければ非表示）。
- **`ap_uri`（UNIQUE）**: ローカル行も `https://{local_domain}/users/{username}` を持つので、自ドメインの Actor URI がリモート解決経路に入っても `ON CONFLICT (ap_uri)` で影の `fedi` 行はできない（入口のガードと二重防御、`docs/protocols.md` 5節）。
- **退会済みの除外**: `find_by_username_domain` は `withdrawn_at` のあるアクターを除く（プロフィール・フォロー解決・検索等）。退会済みも解決できないと処理が失敗する内部処理（AP 受信の同一性検証等）は、あえて不自然な名前の `find_including_withdrawn_by_username_domain` を使う（呼び出し側にどちらかを意識させるため）。
- **シングルホストモード**（`instance_domain` 参照）で作られたローカルユーザーは `domain='localhost'`、`at_did`/`at_signing_key_pem` は NULL（PLC genesis をしない）。
- **「DNS TXT 登録完了待ち」**: `pending_did_provisions` に行がある間は `at_did`/`at_signing_key_pem`/`at_rotation_key_pem` が NULL で、シングルホストモードの DID 無しユーザーと同じに扱う（ATP のイベントを出さない）。
- `birth_date`/`birth_date_public`: Misskey 互換の `birthday`。`birth_date_public`（既定 `false`、seiran 独自）は `vcard:bday` で Fedi に出すかどうか。Bsky の `#personalDetailsPref` は常に非公開（`docs/protocols.md` 3節）。
- `hide_from_algorithmic_recommendations`: `contentVisibilityDeclaration` のローカルキャッシュ（`docs/protocols.md` 3節）。
- `hide_from_unauthenticated`: プロフィールの self-label `!no-unauthenticated`（ログアウトしたユーザーに表示しないよう求める）。`commit_profile` がここからラベルを付ける（`docs/protocols.md` 3節「self レコードで表すプライバシー設定」）。
- `allow_activity_subscriptions`: `app.bsky.notification.declaration` の `allowSubscriptions`（`followers`/`mutuals`/`none`、CHECK 制約、既定 `followers`）。
- `is_locked`: フォロー承認制。投稿の公開範囲には影響しない（`docs/protocols.md` 2節）。
- `auto_accept_followed`: 承認制のとき、本人がフォロー中の相手からの申請を自動承認する（既定 `false`）。`is_locked` が `false` の間は効かないが値は保持する。この列を知らない古い版の INSERT が無停止更新中に失敗しないよう、DEFAULT を持たせている。
- `at_rotation_key_pem`: アカウント単位の PLC ローテーションキー（`docs/account_migration.md` 6節）。NULL は、この列より前に作られた/転入したアカウントの取り残しだけ。
- `atp_activation_pending`: DID 転入でレコードを取り込み終えて有効化するまで true。この間の ATP への書き込みはコミットせず `atp_deferred_writes` に積む（下記「ATP リポジトリ関連」）。転入のアカウント作成（`materialize_account`）で立て、有効化で積んだ書き込みを流し終えたら下ろす。
- `did_moved_out_at`: DID 転出済みの時刻（`submitPlcOperation` 成功か `deactivateAccount` で設定）。読み取りは通常どおりで、書き込みだけ拒否する。
- `claimed_ap_uri`/`claimed_at_did`: 相互申告マージ（#236）用の、まだ確認できていない自己申告（`bsky` 行が申告する AP Actor URI、`fedi` 行が申告する DID）。相互一致で結婚したら `remote_seiran` に昇格して NULL に戻す。相互に申告し合う2行の共存は複合 UNIQUE `actors_mutual_claim_key` で禁止し、既存行へ申告を書き足して相互に申告し合う形になるときは2行を統合する（`docs/protocols.md` 11節、`seiran_actor_merge`・`repository::actor_merge`・`unique_retry`）。
- `atp_declaration_pending`: Bluesky 側の行（`bsky`）を、DID 側の宣言レコードを確かめずに作った印（AppView の検索結果の取り込み、`DeclarationLookup::Deferred`）。`ActorMetadataResolve` が宣言を取って下ろし、印のある行は `WhenNew` の経路でも取り直す（`docs/protocols.md` 11節）。既定 `false` で足したので、既存の行は確かめ済みの扱い。
- `at_handle`: ATP ハンドル。`remote_seiran` の `username` は Fedi 側のまま固定されるので、Bsky ID の表示にはこれを使う。発見・再訪問のたびに最新にする（`discover_bsky_actor`）。
- `bridge_real_actor_id`: ブリッジユーザーから実ユーザーへのリンク。
- `seiran_pair_actor_id`: 使っていない（常に NULL）。削除を検討中。

- `pds_host`/`pds_host_checked_at`: ATP アカウントの所属サーバー（DID ドキュメントの `#atproto_pds` のホスト）と、それを確認した時刻。Bsky 行は `domain` が空なので、拒否サーバーの判定にはこちらを使う。拒否ホストが登録されているときだけ解決し、1日ごとに解決し直す（`denied_host::refresh_pds_host`）。

### `denied_hosts`（拒否サーバー）
`host` が主キー（小文字・ポートやパスを除いたホスト名）。登録したホストとそのサブドメインに属するリモートアクターの扱いは `docs/architecture.md` の「拒否サーバー」。判定の SQL 関数:
- `host_is_denied(h)`: `h` が登録ホストそのものか、そのサブドメインか（`right(h, length(host)+1) = '.' || host`。`LIKE` だと `_`・`%` がワイルドカードになるため使わない）。
- `actor_is_denied(actor_id)`: ローカル以外で、`domain`（AP）か `pds_host`（ATP）のどちらかが該当するか。リモート seiran はどちらの経路で届いても同じ扱いになる。
- `actor_is_locally_followed(actor_id)`: ローカルの誰かが承認済みでフォローしているか、いずれかのリストのメンバーか（投稿を受け取る条件。Jetstream の `bsky_ingest::saveable_author` と同じ）。
- `actor_is_kept_off_public_feeds(actor_id)`: `quarantine` ロールのローカルユーザーか、拒否サーバーのアクター。`global_timeline` とハッシュタイムラインが除外に使う。

### `actors.notes_count` / `followers_count` / `following_count`（非正規化カウンタ）
Misskey 互換 `users/show` の一括取得やプロフィールの件数は、COUNT ではなくこれらを読む。
- `notes_count`: `repository/post.rs` の INSERT 系と `soft_delete_by_*` が data-modifying CTE（`WITH x AS (INSERT/UPDATE ... RETURNING ...) UPDATE actors ...`）で、実際に行が変化したときだけ加減する（`GREATEST(count - 1, 0)` で負にしない）。対象は `deleted_at IS NULL` の投稿（リポストも1件）。
- `followers_count`/`following_count`: `trg_follows_sync_counts` トリガーが `follows` の変更のたびに、該当アクターの `status='accepted'` を COUNT し直して SET する。増減方式は一度どこかで更新が漏れると差が積み上がって戻らないので、書き込み頻度が `posts` ほど高くない `follows` は毎回数え直す（インデックスで十分速い）。

### Bsky流入アクターの保存方針（`bsky_actor_is_engaged`）
Jetstream はフォロー中・リストメンバーの DID だけを購読するが、その投稿のメンション facet に出てくる無関係な第三者まで `actors` に保存すると、関わりの無い行が際限なく増える。

`bsky_actor_is_engaged(actor_id)`（SQL 関数）が保存するかどうかを決める唯一の場所。いずれかが真なら保存する: 投稿を保存済み、ローカルユーザーのフォロワー/フォロイー、リストのメンバー、ローカル投稿への返信・引用・リポスト・リアクションの主、ローカルユーザーとの DM、`blocks`/`mutes`/`poll_votes`/`reports` からの参照（FK があるため）。適用するのは Jetstream 経由の受動的な発見（`firehose.rs` の `resolve_or_upsert_bsky_actor` 系）だけで、ユーザーが能動的に参照した経路（フォロー・プロフィール閲覧・「開く」・検索）は無条件に保存する（関与ゼロからの新規フォローができなくなるため）。

メンション facet の未知 DID は先に解決・保存しない。表示時に、他の経路で保存済みの DID だけがハンドルになる。

### `actors.suspended_at`（ユーザー凍結）
ローカル・リモート共通の凍結状態。`withdrawn_at` と同じく actors 側に持つことで、enforcement を1本の列・クエリ経路に揃える。

- **API**: `extract_auth` が凍結中のローカルユーザーの全 API を `ACCOUNT_SUSPENDED` で拒否する。例外は `GET /api/auth/me`（`extract_auth_allow_suspended`）で、フロントが凍結専用画面（ユーザー名とログアウトボタンだけ）に切り替える入口。ログイン自体は成功する。
- **フォローリクエスト**: 凍結中のフォロワーからの `pending` フォローは、リクエスト一覧・件数・一括承認の対象から除く（行は残るので、凍結解除後にまた現れる）。
- **表示**: `actor_is_hidden_for_viewer`（SQL 関数）が無条件に凍結を判定するので、タイムライン・通知・リアクション一覧・ハッシュタグ・フォロー一覧・ピン留めから除かれる。単体取得（`find_by_id`/`find_by_id_for_viewer`）はこの関数を通らないので、パーマリンクやスレッドの遡りでは実データを返す。
- **参照の埋め込み**: 引用・リポスト・返信先の `NoteResponse.author_suspended` を立て、フロント（`NoteCard` の `isMainSubject`）が埋め込み表示のときだけ本文を「凍結されたユーザーのポストです」に差し替える。
- **AP 受信**: inbox が署名者の凍結で 403、ジョブが `activity.actor` の凍結で Follow/Create/Like/EmojiReact/Announce を破棄する（Undo/Delete/Update は対象外）。
- **ATP 受信**: firehose が新規投稿の対象判定に `suspended_at IS NULL` を含め、リポスト・いいねも確認する。
- **管理 API**: `POST /api/admin/actors/:id/suspend`・`unsuspend`（actor_id 起点）、`GET /api/admin/suspended-actors`。ユーザー管理の `POST /api/admin/users/:id/suspend` と通報画面の `suspend-user` も同じ列を更新する。

マイグレーション `20260728020000_repair_duplicate_fedi_actors.sql` は、壊れた UNIQUE index のせいで同じ AP URI のリモート Fedi actor・投稿が複数行に分かれた環境の修復用。最小 ID に統合して全 FK を付け替え、index を作り直す（ローカル/ATP の identity を含む重複は自動統合せず停止する）。

### TOTP（`user_totp` / `user_totp_recovery_codes` / `totp_disable_requests`）

- `user_totp`: ユーザーごとに最大1行。セットアップ開始時は `enabled=false` で暗号化済みシークレットを保存し、初回コードの検証と10件のリカバリーコード発行が成功したトランザクションで `enabled=true` にする。
- `user_totp_recovery_codes`: Argon2 ハッシュだけを保存し、使用時に `used_at` を原子的に設定する。
- `totp_disable_requests`: 登録メールへ送る1時間有効のワンタイムトークン。消費時に行を消してから `user_totp` を消す。
- `users.email_2fa_enabled`: メールによる二段階認証の設定（既定 false）。TOTP とは独立に切り替える。
- `user_trusted_devices`: ブラウザが持つトークンの SHA-256（`token_hash`、UNIQUE）・`last_used_at`。期限は無い。ユーザー削除で CASCADE。パスワード変更・全セッション失効・二段階認証の無効化で、そのユーザーの行を全部消す。
- いずれも `users` の削除で CASCADE。

### パスキー（`user_passkeys` / `passkey_challenges`）

- `user_passkeys`: ユーザーごとに複数行。表示名・credential JSON・登録日時・最終利用日時。
- `passkey_challenges`: WebAuthn の state を UUID に対応づける。5分で失効し、完了時に `DELETE ... RETURNING` で一度だけ消費する。`user_id` は NULL 可（ユーザー名なしログインの開始時は未確定）。

### `posts` の設計
`id`（Snowflake）が `sinceId`/`untilId` ページネーションの主軸。`TimelinePost` を返すクエリは `timeline_post_columns!()`/`timeline_post_joins!()` で列を揃える（`docs/coding_rules.md` 2節）。

- `deleted_at`: 論理削除（Tombstone）。ATP は MST 上の署名付き履歴を壊せないため。`atp_tombstone_cid` に削除証明の CID を持つ。
- `metadata`（JSONB）: プロトコル別の拡張情報の格納庫。
- `emoji_map`（JSONB）: 本文の `:shortcode:` → 画像URL。Fedi 受信は AP の `tag`、ローカル投稿は本文の候補（`extract_shortcode_candidates`）を `custom_emojis` と照合して、作成時に解決して保存する（表示時には解決しない）。
- `content_html`（nullable）: リモート Fedi 投稿だけが持つ、許可リストでサニタイズした HTML。`body` は Misskey 互換 API・Bsky 配送・検索・ハッシュタグ抽出が前提とする唯一の形式なので変えず、構造を保った表示用にこれを別に持つ（`docs/protocols.md` 6節）。ローカル・Bsky・この列より前の投稿は NULL。
- `mention_facets`（JSONB、既定 `[]`）: Bsky 投稿のメンション facet（`[{"byteStart","byteEnd","did"}]`）。ハンドルは可変なので `emoji_map` と違い表示時に解決する。
- `is_local`（非正規化）: ローカル TL がリモート投稿の多い環境で遅くならないように持つ。`BEFORE INSERT` トリガー `trg_posts_set_is_local` が `actors.actor_type` から導出するので書き漏れない。
- `parent_original_post_id`: ループバック・一般ブリッジ重複のハードリンク（`docs/protocols.md` 5節）。`seiran_post_uuid` は使っていない（削除検討中）。
- ブリッジポスト（`docs/protocols.md` 5節）: `bridge_of_post_id`（解決済みの元ポスト）、`bridged_original_uri`（元ポストの識別子の生値。ブリッジポストかどうかはこちらの NOT NULL で判定）、`ap_bridge_post_id`/`atp_bridge_post_id`（元ポスト側から見たブリッジポスト）。部分インデックス `idx_posts_bridge_pending`（`bridge_of_post_id IS NULL AND bridged_original_uri IS NOT NULL`）で未解決のブリッジを探す。
- `claimed_ap_object_id`/`claimed_at_uri`: 他 seiran 間の投稿マージ（#237）用の、`seiranPost.counterpartPostId` で申告されたまだ未確認の相手側ID。相互一致でマージしたら NULL に戻す。相互に申告し合う2行の共存は複合 UNIQUE `posts_mutual_claim_key`（`deleted_at IS NULL` の部分インデックス）で禁止する。
- `visibility`（ENUM: `public`/`unlisted`/`followers_only`/`direct`）と `deliver_fedi`/`deliver_bsky`（配送先）は独立した軸。リプライは親の可視性を継承する。
- `thread_root_post_id`: DM のスレッド起点（`direct` 以外は NULL）。
- `reply_count`/`quote_count`/`repost_count`（非正規化）: 都度 COUNT するとタイムラインで N+1 になるため。`trg_posts_relation_counts_insert`（INSERT で親を +1）と `trg_posts_relation_counts_delete`（`deleted_at` の NULL → 非NULL で -1）が管理する。挿入経路が多いので、Rust 側ではなくトリガーに一元化している。
- `pending_bsky_quote_uri`/`pending_bsky_quote_cid`: 画像の変換版の完了待ちで遅らせた引用投稿の引用元 strongRef。遅延コミットが `recordWithMedia` を組み立て直すのに使い、コミットで NULL に戻す。
- `pending_bsky_media_file_id`: `BskyPostCommitDeferred` が待っている `media_files.id`。起動時リカバリが `resolve_bsky_embed` の優先順位判定を再現せずに済むよう、作成時に保存する。コミット成功で NULL に戻す（`docs/architecture.md` 5節）。
- `bsky_reply_allow`（JSONB、NULL = 制限なし、`[]` = 投稿者以外は返信不可）/`bsky_quote_disabled`: リモート Bsky 投稿の threadgate の `allow` と、postgate の `#disableRule` の有無（`docs/protocols.md` 3節）。
- `language`: ISO 639-1。Bsky の `langs` にだけ使う。許可値（`SUPPORTED_LANGUAGES`、7言語）はアプリ層で検証する。NULL なら `langs` を省略する。
- `poll`/`poll_update_received`/`poll_fetched_at`: 下記「アンケート」。
- `edited_at`: 現在の内容に編集された日時。NULL なら未編集。下記 `post_versions`。
- `scheduled_post_id`: 予約投稿から作った投稿の元の予約 ID（部分 UNIQUE `posts_scheduled_post_id_key`）。下記「予約投稿」。
- `{reply_to,quote_of,repost_of}_ap_uri`/`_ref_status`（ENUM `post_reference_status`: `pending`/`gone`）: 取り込み時に解決できなかった参照（`docs/protocols.md` 1節・4節）。

### `post_versions`（編集前の内容）
編集された投稿の過去の版。現在の内容は `posts` にあり、ここには置かない（タイムラインのクエリが版を意識しなくて済むように）。`version` は1から始まり、`written_at` はその版の内容になった日時（最初の版は投稿日時）。添付は `post_attachments` を差し替えるので、版ごとに JSON で持つ。引用元（`quote_of_*`）は `posts` と同じ形で持つ。Fedi の編集には回数の制限が無いため、1投稿20版で打ち切り、最初の版は必ず残す（`repository::post_edit`）。

### 予約投稿（`scheduled_posts`）
投稿 API の本文（`CreateNoteRequest`）を `request`（JSONB）にそのまま持ち、予約日時（`scheduled_at`）に投稿処理へ流す（`docs/architecture.md` 11節）。`posts` に公開前の行を作らないのは、可視性判定・タイムライン・検索・配送のすべてに「公開前」の状態を持ち込まないため。
- `failure_code`: NULL なら投稿待ち、値があれば投稿できなかった理由のエラーコード（`failed_at` はその時刻）。投稿できなかった予約は利用者が編集・再予約・削除するまで実行しない。実行対象の抽出は部分インデックス `idx_scheduled_posts_due`（`failure_code IS NULL`）。
- `revision`: 編集のたびに進める版。実行側は読んだ版の行を投稿の INSERT と同じトランザクションで消し（`scheduled_post::delete_for_publish`）、消せなければ投稿ごと取り消す。実行中に編集された予約を古い内容で投稿しないため。
- 二重投稿は `posts.scheduled_post_id` の部分 UNIQUE（`posts_scheduled_post_id_key`）で防ぐ: 同じ予約を同時に実行した側のうち、後から INSERT した側が一意制約に拒まれる（`post::is_scheduled_post_already_handled`）。
- 保持数の上限（ロール別、`site_settings` の `scheduled_post_max_{user,moderator}`）は、数える文と作る文をアクター単位のアドバイザリロックで直列化して守る（`scheduled_post::insert_if_under_limit`）。
- アクターの削除で消える（`ON DELETE CASCADE`）。凍結では消さない。
- `request->'attachment_ids'` に入っているメディアはメディア GC の対象外（`maintenance::ORPHANED_MEDIA_FILE_CONDITION`）。

### ダイレクトメッセージ関連（`post_recipients` / `dm_read_states` / `bsky_convo_links`)
DM は `visibility='direct'` の投稿として `posts` に格納し、Misskey 互換クライアントからも読み書きできる（フロントはタイムライン取得時に `direct` を除外するパラメータを付ける）。

- `post_recipients`: 宛先（`post_id`/`actor_id` の UNIQUE）。Bsky 宛は1対1のみという制約はアプリ層で検証する。
- `posts.thread_root_post_id`: 同じ起点を持つ `direct` 投稿の集合をメッセージセッションの単位にする。INSERT 時に再帰で遡らず、親が `direct` なら親の値をコピーし、そうでなければ自分の ID（伝播コピー）。メッセージ履歴はこの値で束ねて `id` 昇順に並べる（ツリーにしない）。
- `dm_read_states`: `(actor_id, thread_root_post_id)` PK のスレッド別の最終既読ポストID。
- `bsky_convo_links`: スレッド起点と Bsky convoId の対応（`getConvoForMembers` の呼び出しを減らす）。`last_synced_message_id` は受信ポーリングのカーソル。`links_restored` は過去のメッセージにリンクを補い終えたか（`docs/protocols.md` 9節）。
- `posts.bsky_message_id`: Bsky 側のメッセージID。部分 UNIQUE で受信ポーリングの再実行による重複取り込みを防ぐ。送信したメッセージにも `sendMessage` の応答から書き戻す（`addReaction` に必要なため）。

### `dm_bsky_reactions` / `dm_hidden_messages`
Bsky 宛の DM は制約が違うので専用テーブルで扱う（fedi/local のみの DM は `reactions` と通常の削除、`docs/protocols.md` 9節）。

- `dm_bsky_reactions`: `UNIQUE (post_id, actor_id, content)`。Bluesky のチャット API は1ユーザーが異なる Unicode 絵文字を複数付けられる（メッセージ全体で最大5件）ので、`reactions` の「1人1個」とは別モデル。相手発のリアクションは `bsky_dm_poll` が `sync_bsky_reactions` でメッセージ単位に置き換える。
- `dm_hidden_messages`: `(actor_id, post_id)` PK の閲覧者ごとの非表示フラグ（`deleteMessageForSelf` 相当）。Bsky 宛でないメッセージにも使える。`thread_messages` は `NOT EXISTS` で除く。

### `reactions`
`UNIQUE(post_id, actor_id)`（Misskey と同じ1人1個）。
- 記録・切り替えは `ReactionRepository::upsert` が1トランザクションで行う（`INSERT ... ON CONFLICT DO NOTHING` で新規を試み、既存なら `SELECT ... FOR UPDATE` で旧値を読んで `UPDATE` し、旧値を返す）。取り消し（`delete_local`）は `DELETE ... RETURNING` で消した行の `ap_activity_id`/`at_uri`/`emoji_url` を返す。旧値（AP の Undo や ATP の Like 削除の対象）を別の文で読むと、連打や同時操作で実際に上書き・削除した行とずれ、リモートに取り消されない Like が残る。
- `content` の Unicode 絵文字は、異体字セレクタ（U+FE0F）を除いて保存する（`normalize_reaction_content`。Misskey と同じで、ZWJ で結合した絵文字はそのまま）。見た目の指定だけの不可視文字で、付くかどうかは入力元の実装次第なので、残すと同じ絵文字が別々に数えられる。`notifications.reaction` も同じ形。除かない版が書いた行も残りうるので、内容での照合（`actors_for_reaction`・`delete_local`・お気に入りの判定）は U+FE0F の有無を無視する。Bsky の DM（`dm_bsky_reactions`）は相手側の値と照合するので除かない。
- `content`: Unicode 絵文字、またはカスタム絵文字の `:shortcode@host:`（Misskey と同じ）。ローカルは `:shortcode@.:`、Fedi 受信は reactor の解決済みドメイン（ワイヤ上のホストは信用しない）。ホストの無い `:shortcode:` はリモートから来た古いデータで、読み出し側でローカル相当と解釈する（ローカルの古いデータはマイグレーションで `@.` に書き換え済み）。AP の `tag[].name` はホスト無しの shortcode（`docs/protocols.md` 2節）。
- `emoji_url`: カスタム絵文字の画像URL（Unicode は NULL）。upsert は `emoji_url` も上書きするので、書き込む3経路（`create_reaction`・AP の `handle_reaction`・ATP の `handle_inbound_like_create`）はカスタム絵文字なら必ず解決してから渡す（`None` を渡すと正しい値を消す）。
- `id`: `posts`/`notifications` と同じ Snowflake（呼び出し側で採番）。`notifications.reaction_id` の重複排除と、プロフィールの投稿＋リアクション混合フィード（`GET /api/users/posts?includeReactions=true`）の時系列マージに使う。切り替え時は `id`/`created_at` も更新する（新しいイベントとして先頭に来る）。

### `remote_emojis`
AP 受信（本文・表示名・リアクション）で見つけたカスタム絵文字を `(shortcode, domain)` ごとに `upsert_seen` するカタログ（`first_seen_at`/`last_seen_at`）。`tags` は Emoji tag の `aliases`/`tags`/`keywords`、`license` は Misskey の `_misskey_license.freeText`。再受信時に空の値で既知の値を消さない。画像は取り込まない（表示はメディアプロキシ経由）。
- 数万件になるため一覧は必ず `LIMIT` 付きで返す（管理画面は `(last_seen_at, id)`、Misskey 互換 API は `id` のカーソル）。`last_seen_at` にはインデックスを張らない。全走査でも数十ミリ秒で済む一方、張ると受信のたびの `last_seen_at` 更新が HOT 更新でなくなる。

### `follows`
`status`（`pending`/`accepted`）。
- `upsert_pending` は既存行の状態を変えず（`ON CONFLICT DO UPDATE SET status = follows.status` で行ロックを取りつつ現在値を返す）、`Inserted`/`AlreadyPending`/`AlreadyAccepted` を返す。承認済みのフォローを再操作で `pending` に戻さないため。
- ATP の follow レコードを伴うフォロー（ローカル・Bsky 宛）は、先に `atp_rkey` が NULL の accepted 行を確保し（`insert_accepted_with_rkey(.., None)`、`ON CONFLICT DO NOTHING`）、確保できたリクエストだけが ATP にコミットして `set_atp_rkey` する（`follow_exec::establish_atp_follow`、失敗したら行を消す）。先にコミットすると、連打で follow レコードが2件でき片方の rkey が失われる。
- 部分インデックス: フォロワー取得・AP 配送用の `(target_actor_id, follower_actor_id) WHERE status='accepted'` と、フォロー先取得用のカバリング `(follower_actor_id) INCLUDE (target_actor_id) WHERE status='accepted'`。
- `pending_follow_activity`（JSONB）: 承認制のローカルアクター宛に Fedi から届いた生の Follow。承認/拒否のときに Accept/Reject で `id` 等を参照するため（ローカル間では NULL）。

### `bsky_remote_list_membership_cache`
`list_uri` PK の、リモート Bsky リストの全メンバー DID（`member_dids`、`checked_at` から24時間）。threadgate の `#listRule` 評価（`queries::is_list_member`）専用。無い・期限切れなら `Job::BskyListMembershipResolve` が丸ごと置き換え、その場は制限なしとして応答する。

### `remote_follow_snapshots`
`follows` は seiran が関わる関係しか持たないので、リモート Fedi アクターの followers/following を AP で直接取った結果を `(actor_id, direction)` ごとに丸ごと上書きキャッシュする。`actor_uris`（JSONB）、`complete`（上限に達せず全体を取れたか）。

### フォローインポート（`follow_import_requests` / `follow_import_items`）
- `follow_import_requests`: 実行1回＝1行（`running`/`completed`/`cancelled`）。`UNIQUE (actor_id) WHERE status='running'` で実行中を1本に制限する。
- `follow_import_items`: 対象1件＝1行（`pending`/`succeeded`/`already_following`/`failed`）。既にフォロー済みだったものを `succeeded` と分け、「成功」の件数を新規 `follows` の数と一致させる。

### 絵文字インポート（`emoji_import_requests` / `emoji_import_items`）
- `emoji_import_requests`: 実行1回＝1行（`preparing`/`running`/`completed`/`cancelled`/`failed`）。サイト全体の絵文字を扱うので、`UNIQUE ((true)) WHERE status IN ('preparing','running')` で実行中をサイト全体で1本に制限する。`total` は ZIP の meta.json を読み終えるまで（`preparing` の間）NULL。`failed` の理由は `error_reason`（コード）と `error_detail`。`user_id` は開始した管理者。
- `emoji_import_items`: meta.json の絵文字1つ＝1行（`pending`/`imported`/`skipped`/`failed`）。ZIP 内のファイル名・ショートコード・カテゴリ・`aliases`（タグになる）・ライセンスを持つ。スキップ・失敗の理由は `reason`（`already_exists`・`invalid_shortcode`・`file_missing`・`image_error` 等のコード。文言はフロントが言語別に持つ）と `detail`。
- 進捗の件数はリクエスト側に持たず、items を `COUNT(*) FILTER` で数える（2テーブル間の不整合を起こさない）。キャンセルはリクエストの `status` を変えるだけで、残りの `pending` はそのまま。

### `blocks` / `mutes` / `repost_mutes`
`follows` と同型の有向関係 + UNIQUE。ブロックは相手が Bsky ならコミットの `atp_rkey` を保存し、Fedi なら AP `Block` を送る。ミュート・リポストミュートはローカル効果だけなので `atp_rkey` を持たない。

- 退会時はこの3テーブルの当該アクターが関わる行（両方向）を物理削除する（「退会済みアクターは他者から存在しない」）。一覧クエリ（`list_blocked`/`list_muted`）にも `withdrawn_at IS NULL` を課す（物理削除より前に残った行へのフェイルセーフ）。
- タイムライン・通知の相互非表示は `actor_is_hidden_for_viewer(viewer_id, other_id)`（ブロック・ミュート・退会済み・凍結を OR 判定）に集約する。ブロックはミュート相当の非表示も兼ねる（別途 `mutes` 行を作らない）。タイムラインはリポスト元の投稿者にも同じ判定を課す（`repository/feed.rs` の `repost_target_not_hidden_sql!`。元投稿が未取り込みで投稿者が分からないリポストは通す）。`viewer_id` が NULL（未ログイン）ではこの関数を通らない箇所があるので、`list_following`/`list_followers` 等は `withdrawn_at IS NULL` を独立の条件としても課す。
- プロフィールのアクティビティ（`timeline_by_actor_filtered`・`reactions_by_actor_for_feed`）とピン留め（`list_timeline_by_actor`）は、`actor_is_hidden_for_viewer` からミュートを除いた `actor_profile_is_hidden_for_viewer(viewer_id, other_id)`（ブロック（方向不問）・退会済み・凍結）で判定する。ミュートは流れてくるもの（タイムライン・通知）だけを隠し、自分から開いたプロフィールでは隠さない。
- `repost_mutes` は通常投稿を出したままリポストだけを隠す。リポストの判定は `p.repost_of_post_id IS NOT NULL OR p.repost_of_ap_uri IS NOT NULL`（未解決のリポストは `repost_of_post_id` が NULL なので）。`repost_is_muted_for_viewer(viewer_id, reposter_id)` はホーム/ローカル/ソーシャル/グローバルの4つのタイムラインだけに適用し、プロフィールや個別投稿・スレッドには適用しない。
- 各リポジトリは、タイムラインの関係フラグ付与（`attach_relationship_flags`）用に「1閲覧者×複数ID」の一括判定（`find_statuses_among`/`list_muted_among`/`find_relationships_among`）を持つ。

### 可視性判定の SQL 関数
- `post_is_visible_to(viewer_id, post_actor_id, post_visibility, p_post_id, exclude_direct)`: `followers_only`/`direct` の判定を1か所に集約する。`viewer_id` が NULL（未ログイン）のときは、投稿者が `actor_type = 'local'` でなければ偽（リモートのデータはローカルユーザーのためのキャッシュで、未ログインには見せない）。未ログイン向けにアクターを返す他のクエリ（フォロー一覧・ハッシュタグ・リアクションしたアクター・OGP プロフィール）も同じ条件を課す。呼び出し側が JOIN 済みの `p.actor_id`/`p.visibility`/`p.id` を渡す（関数内で `posts` を引き直さない、`LANGUAGE sql STABLE`）。第4引数を `p_post_id` にしているのは、`post_id` だと関数内の `post_recipients.post_id` 列が優先解決され、`direct` の `EXISTS` が自己参照で常に真になるため。DM の `thread_messages` もメッセージごとにこれを通す（`is_participant` だけだと、スレッド起点を共有する別のメッセージまで見えてしまう）。`local_timeline`/`global_timeline` は手前で `unlisted`/`followers_only` を除くので、関数の `followers_only` 分岐には到達しない。
- `post_reply_target_followed(viewer_id, p_reply_to_post_id)`: 通常投稿は常に真、リプライは親の投稿者が本人かフォロー中のときだけ真。ホーム/ソーシャルの「フォロー中」部分（ソーシャルのローカル全体部分には適用しない）と、WebSocket のホーム配信（`find_home_recipient_ids`）が共有する。引数名の理由は上と同じ（`posts.reply_to_post_id` との衝突回避）。
- `bridge_group_post_ids(p_post_id)`: 投稿とブリッジ関係にある投稿（元ポストと、その `ap_bridge_post_id`/`atp_bridge_post_id`）の id 配列。どの投稿から引いても同じ集合になる。リアクションの合算表示に使う（`docs/protocols.md` 5節「ブリッジポスト」）。
- リプライ作成（`resolve_reply_context`）は返信先を `find_by_id_for_viewer` で取り、見えない投稿へのリプライを `REPLY_TARGET_NOT_FOUND` で拒否する（ブロックは `check_not_blocked` が別に見る）。リポスト・引用は `followers_only`/`direct` を一律禁止する。
- これらの関数は `EXISTS` を含むのでインライン化されず、呼び出し1回ごとに十数µsかかり、プランナからは選択率もコストも見えない。候補を大量に読むホーム/ソーシャル（フォロー中部分）/リストの候補抽出だけは、同じ判定をマクロ（`post_visible_to_viewer_sql!`・`reply_target_followed_sql!`・`repost_not_muted_sql!`・`actor_not_hidden_sql!`、`repository/feed.rs`）でクエリに展開する。関数とマクロの判定が一致することは結合テスト `visibility_macros_match_sql_functions` が確認するので、判定を変えるときは両方を変える。

### `instance_domain`
自ホストドメインの確定値。いつでも書き換えられる `site_settings` と分けているのは、ドメインの変更が `actors.domain`・DID 文書・`ap_uri` に深く食い込み整合性を壊すので、「一度確定したら不変」を構造で保証したいから。`id SMALLINT PRIMARY KEY DEFAULT 1 CHECK (id = 1)` で1行だけを許し、`UPDATE` はコードのどこにも書かない。`InstanceDomainRepository::confirm` は `INSERT ... ON CONFLICT (id) DO NOTHING` だけを提供する。実行時は `LocalDomain`（`Arc<OnceLock<String>>`、起動時に1回読む）。

### `remote_instance_meta`
`domain` PK の、連合相手サーバーごとの nodeinfo キャッシュ（`software_name`/`node_name`/`theme_color`/`icon_url`）。書き込み元は `jobs::remote_instance_info_resolve` だけ（`ON CONFLICT DO UPDATE` で全列上書き）。
- `theme_color` は宣言値か、未宣言なら既知の software の固有色、それも無ければ汎用デフォルト（薄いグレー）の最終表示値で、常に非 NULL（フロントや Misskey 互換クライアントはそのまま描けばよい）。
- `node_name` は `metadata.nodeName`、無ければトップページの `<title>`。NULL なら読み出し側（`build_instance_info`）がドメイン名を出す。
- `icon_url` はトップページの `<link rel="icon">`、無ければ実際に取得できた `/favicon.ico`。取れなければ NULL（アイコン無しで表示）。
- Bsky はこのテーブルを使わず `{name: "Bluesky", softwareName: "bluesky"}` を合成する（PDS ごとの nodeinfo が無い）。
- ノート一覧を組み立てるときに未キャッシュのドメインがあれば `RemoteInstanceInfoResolve` を積み、今回はドメイン名を仮の表示名にする。起動時の `spawn_startup_tasks` も、未登録や一部が未取得の行、汎用デフォルト色のまま固有色表に載った software の行をまとめて積む（`docs/protocols.md` 2節）。

### `app_tokens`
MiAuth・Mastodon 互換 OAuth・Misskey 旧来 app 認証・設定画面からの直接発行（`POST /api/account/app-tokens`）で作るトークンは、Misskey のアクセストークンと同じ32文字の英数字ランダム文字列（`generate_app_token`）。`token_hash` に `sha256`（hex）だけを持ち、平文は保存しないので、発行の応答で一度だけ返す。`extract_auth` は JWT として検証できない Bearer 値を `token_hash` で引き当て、`created_at` が `users.token_valid_after` より前なら拒否する。`token_hash` が NULL の行は、ランダム文字列に切り替える前に発行した JWT 形式のトークンで、`id` がその JWT の `jti`（検証後に `status(jti)` で無効化済みか照会する）。行の無い `jti`（自社ログイン等）は常に有効（全トークンの台帳ではない）。このテーブルはクライアント名・発行日時・無効化日時を持つ台帳で、操作は本人のみ。Mastodon 互換の OAuth で発行した行は `oauth_app_id` に発行元アプリを持つ（`GET /api/v1/apps/verify_credentials`・`POST /oauth/revoke` が引く。MiAuth 等は NULL、アプリ行が消えると NULL にしてトークンの失効管理は残す）。

### `oauth_apps` / `oauth_authorization_codes`
Mastodon 互換 API の OAuth（`docs/protocols.md` 7.1節）と、Misskey 旧来 app 認証フロー（`docs/protocols.md` 7節）が `oauth_apps` を共用する。クライアントは一度登録した client_id/secret（Misskey は secret のみ）を使い回すので、MiAuth のセッション（プロセス内メモリ）と違い永続化する。`client_secret` と認可コードは平文を持たず SHA-256（hex）だけを保存する。`client_secret_hash` は `UNIQUE`（Misskey の `auth/session/generate`・`auth/session/userkey` が client_id を送らず appSecret 単体でアプリを特定するため）。`description` は Misskey の `Application.description`（Mastodon 側は常に NULL）。`redirect_uris` は登録時に申告された配列で、Mastodon の認可要求はこの完全一致を要求する（Misskey の `callbackUrl` は0または1要素として格納するだけで、一致検証はしない）。認可コードは10分で失効し、トークン交換時に `DELETE ... RETURNING`（`users` と結合してメールアドレスも取る）の1文で消費するので二重交換できない。交換されなかった期限切れコードは新しいコードの保存時に掃除する。PKCE を使った認可は `code_challenge`（S256）を持つ。

### `misskey_auth_sessions`
Misskey 旧来 app 認証フロー専用の認可セッション（`docs/protocols.md` 7節）。`auth/session/generate` が `user_id` NULL（未承認）で発行し、SPA の承認確認画面からの `POST /api/auth-sessions/:token/authorize` が `user_id` を埋める。`auth/session/userkey` は承認済み（`user_id IS NOT NULL`）行を `DELETE ... RETURNING` の1文で消費するので二重発行できない。30分で失効し、`oauth_authorization_codes` と同じく新しいセッション保存時に期限切れ行を掃除する。`oauth_authorization_codes` と統合しなかったのは、コード発行時点で `user_id` が確定している認可コードと違い、こちらは発行時点で未確定（NULL 許容）という構造差があるため。

### `bookmarks`
Mastodon 互換 API のブックマーク（`docs/protocols.md` 7.1節）。本人だけの保存で、相手への通知や AP/ATP 配送は無い。`(actor_id, post_id)` は一意で、登録は `ON CONFLICT DO NOTHING`。`id`（snowflake）は一覧のカーソル（ブックマークした順）。投稿は論理削除されても行は残り、一覧取得時に `find_visible_posts_by_ids` が除く（物理削除・アクター削除は CASCADE）。

### `notifications`
`type`: フォロー・リアクション・メンション・返信・リポスト・引用・`moveRefollowed`/`moveAlreadyFollowing`（seiran 独自）・`app` 等。リポスト・引用の `note_id` は新しいリポスト/引用投稿。

- `source_uri`（ATP Like の `at_uri`、AP の activity id 等）の部分 UNIQUE で、Jetstream/AP の複線受信による重複を防ぐ。
- `reaction_emoji_url`: 通知時点の絵文字画像URL（リアクションは1人1個なので、後で切り替えると過去の内容が分からなくなるため）。 `i/notifications` は `note.reactionEmojis` に加え、独自拡張フィールド `reactionEmojiUrl` としてもこの値を返す。対象ポストが削除済みだと `note` 自体が無く `reactionEmojis` から引けないため、フロントは `reactionEmojiUrl` を優先して絵文字を画像で出す。
- `related_actor_id`: `move*` 専用の2つ目のアクター（移転先。`notifier_actor_id` が移転元）。
- `reaction_id`（`reactions.id`、部分 UNIQUE）: 自分のリアクションが firehose で戻ってきたときの重複排除（`docs/protocols.md` 8節）。他人のリアクションでは NULL なので、絵文字の連投は妨げない。
- `repost_of_post_id`（`posts` への FK、`ON DELETE SET NULL`）: リポスト通知の元ポスト。`note_id` のラッパーが取り消し・削除された後も通知から元ポストへたどるためと、連打抑制（下記）の判定キー。ラッパーが残っていなかった古いリポスト通知では NULL。
- `app_body`・`app_header`・`app_icon`: 種別 `app`（連携アプリが送る通知、`docs/protocols.md` 7節の `notifications/create`）の本文・見出し・アイコンの画像URL。他の種別では NULL。`app` は `notifier_actor_id`・`note_id` を持たない。
- 連打抑制: リポスト・リアクションの通知は、同じ宛先・同じ通知元で、リポストなら `repost_of_post_id`、リアクションなら `note_id`+`reaction` が一致する通知が5分以内にあれば作らない（`NotificationRepository::insert`、`docs/protocols.md` 8節）。直近の判定は Snowflake の `id` の範囲で行うので `idx_notifications_recipient` の範囲走査で済む。

### `actor_also_known_as`
プロフィールの「別のアカウント」。`owner_actor_id` が「`target_actor_id` も自分だ」と申告する片方向の関係（target は解決済みの `actors.id`）。owner はローカルユーザー（本人が API で追加/削除、`resolve_and_upsert_target` で解決）かリモート Fedi アクター（`jobs::also_known_as_sync` が Actor 文書の `alsoKnownAs` を同期）。Bsky アクターは owner にも target にもならない。

`verified`/`last_checked_at` は相手側（ローカル・Fedi のみ）も逆向きに申告しているかの検証結果のキャッシュで、表示時再検証（`AlsoKnownAsVerify`/`RemoteAlsoKnownAsSync`）で更新する（`docs/protocols.md` 2節）。

### `hashtags` / `post_hashtags` / `pinned_hashtags`
ハッシュタグはポストと m:n の永続オブジェクト。`hashtags.name` は正規化済み（先頭 `#` を除き小文字化）で、表示上の大文字小文字は各投稿の本文に任せる。

- 抽出は出自を問わず、最終的な `posts.body` を `hashtag::extract_hashtags` で1回スキャンする（AP 由来の `[#foo](url)` もリンクテキストに `#foo` が残るので拾える、`docs/protocols.md` 6節）。INSERT 直後のベストエフォートで、失敗しても投稿は成立する。
- `pinned_hashtags` は「ホーム画面に追加」の永続化（`pinned_posts` と同じ考え方）。ハッシュタイムラインはピン留めと無関係に誰でも `/tags/:name` で見られる。対象は `visibility IN ('public', 'unlisted')` だけ（発見用の公開フィードなので `followers_only` の例外を設けない）。
- `quarantine` のユーザーと拒否サーバーのアクターの投稿はハッシュタイムラインに出さない（`actor_is_kept_off_public_feeds`。本人の投稿は本人には出す）。

### メディア関連（`media_files` / `post_attachments`)
- `media_files`: `width`/`height`/`blurhash` は NULL 可（動画・音声は持たない）。`bsky_video_*` は Bsky 動画パイプラインとの連携状態。`(sha256, blurhash)` の複合 UNIQUE（`NULLS NOT DISTINCT`）で全体の重複を排除する。
  - 登録は seiran UI・uploadBlob・DID 転入のすべてが `MediaFileRepository::upsert`（`INSERT ... ON CONFLICT (sha256, blurhash) DO UPDATE SET last_uploaded_at = now() RETURNING ...`）を使い、確認から挿入までを原子的にする。uploadBlob 由来は `blurhash = NULL`。
  - `media_bsky_variants`（PK = `media_file_id`、`ON DELETE CASCADE`）: 保存画像が Bsky の blob 上限（投稿画像 2MB、アバター・バナー 1MB）を超えるときの、Bsky に載せる分の lossy WebP。`status` は `pending` → `ready`/`failed` にだけ進み、`sha256`/`size`/`mime_type`/`width`/`height`/`storage_*` は `ready` のときだけ入る。保存画像・ドライブ一覧・重複排除・孤児 GC・容量集計に影響させないため別テーブルにしてある。`getBlob` は `sha256` で引き、プロフィール材料（`repository::actor::atp_profile_material`）は `ready` かつ上限内で、保存画像が上限超過のときだけ変換版の blob を返す。
  - `last_uploaded_at`: 最後にアップロードされた時刻（重複ヒットも含む）。孤立ファイル GC の生存判定はこちらを見る。`created_at` だと、古い孤児が再アップロードで再利用された直後に GC が消してしまう。
  - `is_animated_image`: アニメーション画像由来か（`ImagePipeline::AnimatedPassthrough` のときだけ `TRUE`）。Bsky embed 選択で静止画とアニメGIFを分けるのに使う。
- `post_attachments`: `media_file_id`（ローカル）と `remote_url`/`remote_mime_type`/`remote_thumbnail_url`（リモート）のどちらかが埋まる。
  - `is_sensitive`: NSFW 指定。表示・配送が見るのはこの列だけ。ローカル投稿は投稿の作成時に添付ごとに決める（`CreateNoteRequest.sensitive_attachment_ids`、省略時は `drive_file_sensitivity` から写す）。同じ画像を後から別の投稿に付けても、過去の投稿の指定は変わらない。受信では AP の `attachment[].sensitive`（投稿全体の `sensitive=true` は全添付に伝播させる）、ATP の閲覧注意系 self-label（`sexual`・`nudity`・`porn`・`graphic-media`、種類は区別しない。投稿単位なので全添付）。Jetstream・AppView からの取得・外部 ATP クライアントの `createRecord`・DID 転入のどれでもレコードの `labels` を読む。
- `drive_file_sensitivity`: Misskey 互換 API でドライブのファイルに付けた NSFW 指定（`drive/files/create`・`update` の `isSensitive`）の預け先。`(actor_id, media_file_id)` の行があれば指定あり。Misskey の `notes/create` は添付ごとの指定を持たないので、投稿の作成で `sensitive_attachment_ids` が省略されたときだけ読み、`post_attachments.is_sensitive` へ写す。表示・配送は見ない。`media_files` は同じ内容のファイルを利用者をまたいで共有するので、`media_files` の列ではなく利用者ごとに持つ。
  - `is_gif`: GIF アニメ由来（GIF ピッカー、または `presentation:"gif"`）。フロントは自動再生・ミュート・ループ・コントロール無しで表示する。
- **孤立ファイル GC**（`run_media_gc`、7日周期）: `post_attachments`・`post_record_blobs`（どちらも論理削除されていないポストのもの）/`actors`/`custom_emojis` 等のどこからも参照されず、`last_uploaded_at` から7日以上経った行を消す。論理削除済みポストの添付は参照に数えず、`PostRepository::soft_delete_by_id` がポスト削除と同じ1文でその添付メディアの `last_uploaded_at` を更新して7日の猶予を与える（削除して編集再投稿が、削除直後でも同じメディアを使い回せる）。猶予を過ぎた行は、死んだ `post_attachments` 行（外部キーが残るため）と同じ文でまとめて消す。参照の有無は `NOT EXISTS` で判定する（`post_attachments.media_file_id` はリモート添付で NULL の行が大半で、`NOT IN` だと結果が常に UNKNOWN になり1件も消せない）。削除は、その瞬間に孤立条件を再評価する単一の `DELETE ... RETURNING` で DB を先に確定させてから S3 を消す（DB → S3）。これで「行があれば実体もある」を保ち、途中で参照が増えるレースにも安全（削除0件になるだけ）。S3 の削除に失敗するとゴミが残るが実害は小さい。

### `post_link_cards`（URLカード）
投稿ごとに0件以上のカードを `(post_id, position)`（UNIQUE）で持つ。
- Bsky は `embed.external`（GIF ピッカー由来を除く）から `position=0` の最大1件。ローカル投稿はチェックボックス選択（`link_card_urls`）で複数、Fedi は本文の複数リンクで複数になりうる。
- `title`/`description` は空文字列可、`thumbnail_url` だけ NULL 可。
- `embed_src`/`embed_type`: oEmbed で解決した iframe src と `type`。許可ドメイン（`site_settings.oembed_allowed_domains`）で判定済みの値だけが入る。Fedi/ローカルは `Job::OgpFetch` が INSERT 時に埋め、Bsky は `external` に iframe 情報が無いので `Job::LinkCardEmbedResolve` が後から UPDATE する。
- 取得は `fetch_link_cards_map`（`post_id` 一覧 → `HashMap<i64, Vec<LinkCardResponse>>`）で一括して `NoteResponse.link_cards` に入れる。

### ATP リポジトリ関連（`atp_records` / `atp_blocks` / `atp_repo_events`)
`app.bsky.feed.post` は `posts` で管理し、`atp_records` にはそれ以外のコレクション（`app.bsky.actor.profile` 等）だけを持つ。`atp_blocks` は CAR ブロックの実体。`atp_repo_events` は Relay に配る `subscribeRepos` フレームのログで、`id`（BIGSERIAL）がそのままカーソル（seq）になる。`frame_bytes` にコミット時のフレームをそのまま保存し、再送時に作り直さない（バイト列の差で Relay が切断するのを避ける）。`event_type` は `commit`/`identity`/`account`/`sync`。

`atp_deferred_writes` は、DID 転入の有効化前（`actors.atp_activation_pending`）のアカウントへの ATP への書き込みを、コミットせずに順番どおり積む。取り込んだレコードは `#commit` で流さないので、有効化の `#sync` より前に `#commit` を流すと Relay の知らないコミットを指して連鎖が切れる。1行が1件の書き込みで、`action`（`create`/`update`/`delete`）・レコードの DAG-CBOR（削除では NULL）・参照する blob の CID・投稿なら `post_id` を持つ。有効化の後に `id` 順に通常のコミットとして流し、流したコミットと同じトランザクションで行を消す（`docs/protocols.md`「MSTコミット・subscribeRepos」）。

### `post_record_blobs`（投稿レコードの blob 参照）
ローカル投稿の `app.bsky.feed.post` レコードが参照する blob の `media_files` 行（`(post_id, media_file_id)` が主キー、どちらも `ON DELETE CASCADE`）。URL カードのサムネイル（`embed.external.thumb`）は seiran で取得・再ホストしても外部クライアントが `uploadBlob` しても `post_attachments` に載らないため、これが無いと孤立ファイル GC に消され、AppView/CDN が `getBlob` で取り直すと 404 になる。
- 書き込みは `try_apply_write` が `posts.at_uri` を埋めるのと同じトランザクションで、コミットの `blob_cids` の sha256 に一致する `media_files` 行をすべて入れる（`blurhash` 違いで同じ sha256 の行が複数あっても `getBlob` はどれも使いうる）。画像添付も入るが、`post_attachments` と二重に数えるだけで害は無い。
- `atp_self_settings_backfill`: 列の追加前から self レコード（`app.bsky.actor.profile`・`app.bsky.notification.declaration`・`app.bsky.actor.contentVisibilityDeclaration`）を持っていたローカルアクターの `actor_id`。起動時の `backfill_atp_self_settings` がレコードを読んで `actors` の3列へ反映し、行を消す（読めなかった行も消す）。
- `post_record_blobs_backfill`: 導入前の既存ローカル投稿（`at_cid` あり・未削除）の `post_id`。レコードの CBOR は `atp_blocks` にしか無く SQL で読めないので、起動時の `backfill_post_record_blobs` がデコードして `post_record_blobs` を埋め、行を消す。1行でも残っている間は孤立ファイル GC が1件も消さない（参照を数え漏らすため）。

### ATP セッション認証関連（`atp_app_passwords` / `atp_refresh_tokens`）
- `atp_app_passwords`: `createAppPassword` のアプリパスワードの argon2 ハッシュと `revoked_at`。`revokeAppPassword` が名前で無効化するので、有効なもの（`revoked_at IS NULL`）の中で `(actor_id, name)` を一意にする部分ユニークインデックスを持つ（発行は `ON CONFLICT DO NOTHING` で重複を判定）。
- `atp_refresh_tokens`: refreshJwt の `jti` の `expires_at`/`revoked_at`。更新のたびに古い `jti` を失効させる（ワンタイム）。`app_password_id` はそのセッションを始めたアプリパスワード（メインパスワードなら NULL）で、アプリパスワードの無効化時にそのセッションもまとめて失効させるために使う。
- JWT 自体は保存しない。メインパスワードかアプリパスワードかは JWT の `privileged` クレームに持つ（`docs/protocols.md` 3節）。

### ATP OAuth（`atp_oauth_requests` / `atp_oauth_sessions`）
- `atp_oauth_requests`: PAR で受けた認可要求。`request_uri` の id、`client_id`、検証済みの要求パラメータ（JSONB）、DPoP 鍵の拇印 `dpop_jkt`、機密クライアントなら鍵の `kid`、`expires_at`（5分）。承認で `actor_id`・付与スコープ・認可コードのハッシュと期限（1分）を書き込み、トークン交換で消す（交換は `DELETE ... RETURNING` の1文で、同じコードの二重交換を防ぐ）。期限切れの行は定期的に消す。
- `atp_oauth_sessions`: 承認済みのセッション。`actor_id`、`client_id`、表示用のクライアント名（承認時点の値）、付与スコープ、`dpop_jkt`、機密クライアントなら `client_kid`、現在と1つ前のリフレッシュトークンのハッシュ、`created_at`・`expires_at`（公開クライアントは承認から2週間で固定、機密クライアントはリフレッシュのたびに3か月先へ延ばす）、`revoked_at`。`users.token_valid_after` より前に作られたセッションは失効扱い。

### `atp_preferences`
`getPreferences`/`putPreferences` の不透明な配列（JSONB）を `actor_id` ごとに1行（全置換）。中身は解釈せず、`users` とも同期しない。

### 外部 OIDC プロバイダの紐付け（`user_oidc_links` / `oidc_flows`）
- `user_oidc_links`: 主キー `(user_id, provider)`（1ユーザーにつきプロバイダごとに1つまで）。`provider` は現状 `google` のみ。`(provider, subject)` は UNIQUE（`subject` は OIDC の `sub`。紐付けのキーで、メールアドレスはキーにしない）。`email` はプロバイダが最後に返したメールアドレスを `email_norm::normalize`（小文字化・`googlemail.com`→`gmail.com`）した値で、ユーザーのメールアドレスとの衝突判定にだけ使う。ログインのたびに最新値で更新する。退会時（`withdraw_local_actor`）に、そのユーザーの行を削除する（退会済みユーザーが紐付けていた Google アカウントを、別のユーザーが紐付けられるようにする）。
- **`email` には UNIQUE を付けない**。ログイン時の更新はユーザーのメールアドレスと重なっても拒否しない（すでに重なった事実を反映し、困ったアドレスのユーザーが別のアドレスへ変えたあとで戻るのを防ぐ）ので、DB の制約では一意性を表せない。「ユーザーのメールアドレス（`local_email_claims`）と、他ユーザーに紐付いた `user_oidc_links.email` は重ならない」という規則は、書き込む側が SERIALIZABLE トランザクションで互いの表を読んでから書き、直列化失敗（40001/40P01）を `db::retry_on_serialization_failure` でやり直して守る。対象は通常登録・Google 経由の登録（`create_account`）、DID 転入の確保（`create_request`）、メールアドレス変更（`account_claims::change_email`）、紐付け（`oidc::link`）。ログイン時の更新（`touch_login`）だけは規則の対象外。
- `oidc_flows`: 認可リクエスト（`authorize`: state・nonce・PKCE の `code_verifier`、10分）と、コールバック後にフロントエンドへ渡す一回限りのチケット（`login_ticket` 5分、`register_ticket` 15分。ユーザー名を決める間持つ）。`DELETE ... RETURNING` で一度だけ消費する（`register_ticket` は画面表示のため `peek` で読み、アカウントを作れたあとで消費する）。
- Google で登録したアカウントは `users.password_hash` が NULL（パスワードでのログイン不可。パスワードリセットで設定できる）。

### ユーザー名・メールアドレスの名簿（`local_username_claims` / `local_email_claims`）
ローカルアカウントのユーザー名とメールアドレスの重複を判定する唯一の場所。通常登録（`create_local_account`）と DID 転入（`start`）の両方が、使い始める時点でここへ INSERT し、重複は主キー違反で決まる（`users`/`actors` と転入リクエストをアプリ側で突き合わせると、READ COMMITTED では同時登録をすり抜ける）。実装は `repository::account_claims`。

- `local_username_claims`: 主キー `username_lower`（小文字。大文字小文字違いも同じ名前とみなす）。`actor_id` はアカウントができていればそのアクター、`migration_request_id` は転入が確保した名前ならその転入。転入中は `actor_id` が NULL。退会済みのアカウントの名前も残す（名前を再利用させない）。
- `local_email_claims`: 主キー `email`（`users.email` と同じ表記のまま）。メールアドレスの一意性はこの主キーが担い、`users.email` に UNIQUE は無い（退会済みの行はアドレスをそのまま残すため）。退会時にそのユーザーの行を削除し、退会済みユーザーのメールアドレスはほかのユーザーが使える（ユーザー名の名簿は残す）。`users` を `email` で引くクエリは退会済みを除く。`user_id`・`migration_request_id` は上と同じ意味。メールアドレスの変更は名簿の付け替えと `users.email` の更新を1トランザクションで行う。
- 消えるのは、転入が打ち切られたとき（`actor_id`/`user_id` が NULL の行だけ）。違反時の制約名（`local_username_claims_pkey`/`local_email_claims_pkey`）を `USERNAME_TAKEN`/`EMAIL_ALREADY_REGISTERED` に変換する。

### 既存DID転入（`at_migration_requests` / `at_migration_records` / `at_migration_blobs`）
フォローインポートと同じ親子テーブル＋進捗は COUNT の設計。状態遷移の詳細は `docs/account_migration.md`。

- `at_migration_requests`: 転入1回＝1行。`status`（ENUM `at_migration_status`）が状態機械で、`awaiting_source_2fa` → `fetching_repo` → `requesting_plc_signature`（→ アプリパスワードだった場合だけ `awaiting_source_password` → `requesting_plc_signature`）→ `awaiting_plc_token` → `awaiting_user_confirmation`（確認コードで署名させた後の最終確認）→ `awaiting_dns_txt` → `submitting_plc` → `importing_data` → `importing_blobs` → `deactivating_source` → `completed`。ほかに `failed`（`submitPlcOperation` 前のみ。リトライ・別DID・新規DID切替が可）、`failed_post_submit`（成功後専用、リトライのみ）、`abandoned`（`plc_submitted_at IS NULL` の間だけ選べる打ち切り）。`awaiting_seiran_email` は ENUM に残るが到達しない。 `awaiting_user_confirmation`・`awaiting_dns_txt` の間は `staged_plc_operation`/`staged_signing_key_pem`/`staged_rotation_key_pem`（`signPlcOperation` の結果。PLC 送信が済むまで `new_*_key_pem` に入れないのは、そちらが「提出済み」の印を兼ねるため）と、`pending_did_provisions` と同じ意味の `cf_txt_record_id`/`txt_visible_at`/`dns_locked_until` を使う。
  - `request_token_hash`: 匿名段階の認可トークンの SHA-256（生値は1回だけ返す）。
  - `plc_submitted_at`: 不可逆境界のマーカー。`new_signing_key_pem`（転入後の repo 署名鍵）と `new_rotation_key_pem`（専用ローテーションキー）はこの成功と同時に保存する（後のアカウント作成が失敗しても鍵を失わないよう、`actor_id`/`user_id` の確定とは別ステップ）。
- `at_migration_records`: 取得した生レコード1件＝1行（`request_id, collection, rkey` の UNIQUE）。`bytes` は DAG-CBOR のまま。`imported_at` は `posts`/`atp_records` への実体化の完了。`app.bsky.graph.follow` だけは `follow_materialized_at` で `follows` への反映を別に追跡する（ATP リポジトリへの複製と seiran の社会グラフへの反映は別の処理だから）。
  - `source_deactivated_at` / `source_deactivate_error`: 転入元アカウントの無効化（`deactivateAccount`、ベストエフォート）の結果。成功なら日時が入り、失敗なら理由だけが入る（どちらでも転入は `completed` になる）。この列を足す前に完了した転入はどちらも NULL。
- `at_migration_blobs`: `listBlobs` の CID（`request_id, cid` の UNIQUE）。`imported_at` は `media_files` への保存の完了。`attempts`/`next_attempt_at` は一時的な失敗の回数と次に取り直してよい時刻（それまで他の blob を先に取る）、`given_up_at` は諦めた時刻（転入元に無い・利用者の打ち切り）、`last_error` はその理由。
- `at_migration_requests.repo_refetched_at`: PLC 提出後にリポジトリを取り直し、スナップショットより後の変更を取り込み対象に反映した時刻（打ち切りで取り直しをやめた場合も入る）。`repo_refetch_attempts`/`repo_refetch_next_at`/`repo_refetch_error` は取り直しの一時的な失敗の回数・次に試してよい時刻・理由。`import_aborted_at` は利用者が取り込みを打ち切った時刻。`import_next_run_at` は取り込みのジョブが次に動く予定の時刻（続きを積むときだけ書く。予定を過ぎても動いていない連鎖を定期処理が積み直す。`docs/account_migration.md` 3節）。
- `at_migration_requests.input_wait_since`: 利用者の入力・選択待ち（`awaiting_user_confirmation`・`awaiting_source_password`・`awaiting_plc_token`・`failed`）に入った時刻。入力待ちでなければ NULL。`input_wait_mail_stage` はこの入力待ちで送った案内メールの段階（0: 未送信、1: 入力待ちの案内、2: 打ち切りの警告）。`expired_at` は入力待ちのまま期限が来て打ち切った時刻（利用者による打ち切りは NULL）。期限と案内の流れは `docs/account_migration.md` 4節。
- `at_migration_requests.language`: 案内メール（入力待ちの案内・打ち切りの警告・取り消しの通知）を送る言語（表示言語の8言語のどれか）。`start` のときの画面の言語で、ログイン・再開リンクで戻るとそのときの言語に置き換わる。NULL は記録しない版のサーバーが始めた転入で、英語で送る。
- `at_migration_resume_tokens`: 案内メールの再開リンクのトークン（`token_hash` は SHA-256）。使い捨てで、`expires_at` は打ち切りの時刻。
- `at_migration_requests.agreed_tos_text`: `start` 時点で利用規約チェックボックスに同意していた場合のみ、その時点の `site_settings.terms_of_service_text` の文面を一時保持する。`users`/`actors` 行が確定するのは `submit_plc_token` まで待つため、`terms_of_service_agreements` へのコピーもそこまで遅延する。

### `pending_did_provisions`（DNS TXT 登録完了待ち）
新規ローカルアカウントの DID 発行待ち。1アカウント1行（`actor_id` が PK、`actors` 削除で連鎖削除）。登録時に `users`/`actors` と同じトランザクションで作り、`seiran_common::did_provision` が `cf_txt_record_id`（TXT 作成済み）→ `txt_visible_at`（全権威 NS で公開を確認）→ PLC 送信の順に進め、確定したら DID と鍵を `actors` に移して行を消す（`finalize`、1トランザクション）。

- `at_did`/鍵/`genesis_op`: ローカル計算で確定した DID と、plc.directory に送る署名済み genesis op。PLC 送信が失敗したら鍵ごと作り直して差し替える（DID も変わるので TXT の状態も戻す）。
- `locked_until`: 登録リクエストの直後の1段と定時処理が同じ行を同時に進めないためのリース（`claim` が `UPDATE ... RETURNING` で取る）。外部 API 呼び出しを挟むのでトランザクションで直列化しない。期限切れなら次の処理が引き継ぐ。

### 利用規約同意（`terms_of_service_agreements`）
新規登録画面（Blueskyからの転入を含む）の同意チェックボックスをONにしてアカウントを作成した場合のみ1行作られる。`terms_of_service_text` が空、またはチェックを入れなかった場合は行自体を作らない。

- `user_id`: 対象ユーザー。
- `agreed_text`: 同意した瞬間の `site_settings.terms_of_service_text` の文面そのもの。後から管理者が文面を変更してもこの行の内容は変わらない（「何に同意したか」の証跡のため）。
- 通常登録は `create_local_account` と同じトランザクションで作成し、既存DID転入フローは `materialize_local_account` がアカウント確定と同じトランザクションで作成する（`insert_local_user`）。

### メール短命コード（`email_short_codes`）
二段階認証のメールコード（`purpose='two_factor'`、Web ログインと ATP `createSession` で共通）と PLC 操作署名の確認（`purpose='plc_operation_signature'`）が共有する6桁コード。リンク型（`email_verifications` 等）と違いユーザーが手入力する値なので、コードをハッシュ化して保存する。PLC 操作署名の消費は一致・不一致を問わず同じ `actor_id`+`purpose` の行を全部消す（古いコードの再利用防止）。二段階認証の消費は一致したときだけ、同じ `actor_id`+`purpose` の行を1文で全部消す（不一致では消さない）。

### アンケート（`poll_votes`・`posts.poll`）
- `posts.poll`: `{multiple, options:[{name,votes}], endTime}`。AP の `Question`（`oneOf`/`anyOf`・票数・締切）もローカル作成も同じ形。CW は `posts.content_warning`（AP の `summary`）。
- `poll_votes`: 投稿・回答者・選択肢番号ごとの回答。複数選択では同じ回答者が複数行を持つ。`ap_activity_id` の UNIQUE でリモートの再配送を冪等にする（ローカルの投票は NULL）。
- 票数の加算は、ローカル・リモートとも `repository::poll::increment_poll_votes`（`jsonb_set` の単一 UPDATE、`poll_votes` への記録と同じトランザクション）で行う。読んで+1して書き戻すと同時投票で加算が失われる。ローカル投票（`vote_poll`）は投稿行を `FOR UPDATE` でロックしてから投票済み判定・記録・加算をする。
- 認証付きの読み取りは `poll_votes` から自分の選択を `poll.votedByMe` として付ける。
- **リモートアンケートの生存監視**: `posts.poll` は取り込み時のスナップショットなので、2列で追従する（処理は `docs/protocols.md` 3節）。
  - `poll_update_received`: `Update(Question)` を一度でも受理したか。真なら push 型の実装とみなし、再取得の対象から外す。
  - `poll_fetched_at`: poll を最後に取得・反映した時刻。取り込み時（`set_fedi_content_metadata`）は `created_at` で初期化する。
  - 再取得の判定は `find_stale_remote_poll_post_ids` に `(post_id, しきい値)` を渡して行う。締切前は10分周期、締切後は締切以降に一度も取得していないものだけ。

### 通報（`reports` / `report_comments`）
- `reports`: ローカル・Fedi・Bsky 共通の台帳。通報者・対象 Actor・任意の対象 Post・理由分類・自由記述・`destination`/`remote_host`（対象がリモートかをサーバーが算出）・処理状態を持つ。通報者は送信先を選ばず、常にローカル管理者へ届き、`destination='remote'` だけ管理者が任意に転送できる。
  - 理由分類は8カテゴリ → 計39種の2段階で、`reason_type` に Ozone のトークン名（例: `reasonMisleadingSpam`）を保存する（カテゴリはトークンから導出できるので持たない）。
  - `subject_post_id` は `ON DELETE SET NULL`（投稿が消えても調査履歴を残す）。
  - 自由記述は DB 制約でも300文字かつ1000バイト以下。
  - `forwarded_at`: 転送成功時刻（再送の判断用）。
  - 物理削除せず、`status`/`closed_at` でオープン/クローズを管理する。
- `report_comments`: 管理者・モデレーターだけの内部メモ（通報の削除で CASCADE）。

### Fediverseリレー（`fediverse_relays`）
`inbox_url`（UNIQUE）ごとの参加状態（`pending`/`accepted`/`rejected`）。`follow_activity_id` で Accept/Reject を照合し、離脱時の Undo にも使う。公開投稿の配送先は `accepted` だけ。

## 4. 典型的なクエリパターン

- **`TimelinePost` の共通部品**: SELECT 列は `timeline_post_columns!()`、結合は `timeline_post_joins!()`（`repository/post.rs`）を `concat!` で埋め込む。`#[sqlx(default)]` は `actor_suspended_at`（参照埋め込みと単体取得でだけ後置する列）以外に付けないので、列の書き漏れは実行時エラーになる。参照の `pending`/`gone` の6列は、単体取得（`find_by_id`/`find_by_id_for_viewer`）でだけ取得し、タイムラインでは `None`。
- **可視性**: 閲覧者ごとの可視性は必ず `post_is_visible_to` で判定する（例外はホーム/ソーシャル/リストの候補抽出だけで、同じ判定のマクロを使う。「可視性判定の SQL 関数」参照）。引用・リポスト・返信先の埋め込み（frontend API の `embed_renotes`/`embed_quotes`、Misskey 互換の `fetch_referenced_notes`）は `find_visible_posts_by_ids` を使う。
- **サブクエリ**: `IN (SELECT ...)`/`NOT IN (SELECT ...)` は使わず `EXISTS`/`NOT EXISTS`（`docs/coding_rules.md` 2節、`tests/sql_style.rs` が検出する）。
- **ホーム/ローカル**: `posts` を `id` 降順でページングするだけ。フォロー時に相手の過去ログを取り込んでいるので外部 API を呼ばない（`docs/concept.md`「タイムラインは自前の池」）。
- **タイムラインの候補抽出**（ホーム、ソーシャルのフォロー中部分、リスト。`repository/feed.rs`）: 対象アクター（自分+フォロー中、またはリストメンバー）の数で取り出し方を切り替え、候補 id を取ってから本体の行を引く。
  - 100人以下: 対象ごとに `idx_posts_actor_id` を LATERAL で引いて各 `limit` 件をマージする。仕事量もプランナの推定コストも対象数に比例し、数百人規模で `jit_above_cost`（既定10万）を超えて JIT コンパイル（100ms〜1秒超）が毎回乗るので、多いときには使わない。
  - 100人超: until（無ければ現在）から遡る 1h → 24h → 168h の時間窓を `idx_posts_timeline_active` で走査し、行ごとに `follows`（`list_members`）の一意キーで対象かを照合する。仕事量は窓内の全投稿数に比例し、対象数に依存しない。窓は直前の窓の下限から先だけを読み、`since_id` に届いたら打ち切る。168h でも `limit` に満たなければ残りを LATERAL で取る。窓の境界は `snowflake_id_floor` で id に換算する（`posts.id` は `created_at` から採番した Snowflake）。
- **id カーソル**: `until_id`/`since_id` は `p.id < COALESCE($2::bigint, 9223372036854775807)` / `p.id > COALESCE($3::bigint, 0)` と書く。`($2::bigint IS NULL OR p.id < $2)` は generic plan（sqlx は接続ごとに文をキャッシュし、PostgreSQL は数回目から generic plan に切り替えうる）でインデックスの範囲条件にならず、深いページングが id 降順の読み飛ばしになる（`tests/sql_style.rs` が検出する）。
- **ソーシャル/グローバル**: `social_timeline` は自分＋フォロー中＋ローカル全体（フォロー中の候補と `is_local` の候補をそれぞれ `limit` 件取り、合わせて新しい順に `limit` 件）、`global_timeline` は `local_timeline` から `is_local` 条件を外したもの。同じインデックス（`idx_posts_actor_id`・`is_local`）で足りる。`unlisted`・`followers_only` は、本人やフォロワーが見てもローカル/グローバルには出さず、ホームとソーシャルにだけ出す。リプライ先フォロー条件（`post_reply_target_followed`）はフォロー中の候補にだけ課し、ローカル全体の候補には課さない（ローカルの全投稿を出す設計）。
- **引用関係**: `quote_of_post_id` はローカル作成に加え、AP の `quoteUrl`/`_misskey_quote`/Misskey Hub 互換の Link tag、Bsky の `embed.record`/`recordWithMedia` の受信時にも、保存済み投稿を引いて設定する。
- **参照の pending/gone**: `*_post_id` の NULL は「参照なし」と「未解決」の両方がありうるので、`{reply_to,quote_of,repost_of}_ap_uri` と `_ref_status` を対で持つ（`*_post_id` が非 NULL なら見ない）。`pending` は取得未完了/一時失敗（再取得の余地あり）、`gone` は 404/410 で確定。`resolve_reference` が DB 照合 → 1段だけ取得 → 成功/404・410/その他の3分岐で設定する（取得したノート自身の参照は `resolve_reference_db_only` で DB 照合だけ）。`pending` は `resolve_pending_reference_with_timeout` で再解決する（`docs/protocols.md` 1節）。
- **検索**: 本文検索は pg_bigm（`idx_posts_body_bigm`）。pg_bigm は `LIKE` だけを最適化し `ILIKE` は対象外なので、`LOWER(body) LIKE LOWER(pattern)` とし、インデックスも `LOWER(body)` に張る。アクター検索は用途別: `GET /api/actors/search`（リスト・DM）は表示名と全ハンドル表記を改行で連結した式への部分一致（`idx_actors_search_bigm`、pg_bigm GIN の式インデックス）、Misskey 互換 `users/search`・Mastodon 互換 `accounts/search`/`v2/search`（ユーザー検索）は表示名・全ハンドル表記（ATP ハンドルを含む）・自己紹介を改行で連結した文字列への部分一致（`idx_actors_search_text_bigm`）で、連結式は SQL 関数 `actor_search_text`（名前とハンドルだけの部分は `actor_handle_search_text`、並び順で名前・ハンドル一致を先にするのに使う）に1か所で定義し、索引とクエリの両方がそれを呼ぶ（式を2か所に書くと、食い違ったときに索引が黙って使われなくなる）。索引は書き込みを止めないよう `CREATE INDEX CONCURRENTLY` で作るので、そのマイグレーションは `-- no-transaction` の1文だけのファイルにしている。`GET /api/actors/suggest`（投稿欄）はハンドルの前方一致だけで、`idx_actors_handle_prefix` と `idx_actors_local_bsky_handle_prefix`（`text_pattern_ops` の B-tree 式インデックス）を個別に走査して UNION する。環境依存のドメインをマイグレーションに焼き込まないよう、式中のローカル判定は `actor_type = 'local'` を使う。
