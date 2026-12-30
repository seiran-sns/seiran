# アーキテクチャ

対象読者: seiran のコード全体に手を入れる開発者。現在の動作だけを書く（経緯は `git log`）。

## 1. プロトコル上の位置づけ

seiran は Fediverse (ActivityPub) と Bluesky (AT Protocol) の両方にサーバーとして参加する。

- **AP側**: 一般的な Fedi インスタンスと同じく Actor・Inbox・Outbox・WebFinger を持つ。
- **ATP側**: 外部 PDS を使わず、seiran 自身が各ローカルユーザーの PDS を兼ねる。ユーザーごとに `did:plc` を発行し、投稿のたびに MST をコミット・P-256 署名して公式 Relay（`bsky.network`）へ配信する。AppView は Bluesky 公式のものを使う。

AP は普通のサーバー実装だが、ATP は PDS を自作している。この非対称性が実装の複雑さの主な発生源。

## 2. ワークスペース構成

workspace は6 crate。実行バイナリは `seiran-server` だけで、他は lib。

| crate | 役割 |
|---|---|
| `seiran-common` | 共通基盤。DB・認証・シークレット・ジョブキューとジョブ実処理・AP/ATP クライアント・Repository 層・ストレージ・ストリーミング |
| `seiran-api` | Web API。カスタム API・Misskey 互換 API・MiAuth・XRPC・drive・admin。axum Router と `AppState` |
| `seiran-federation-inbox` | AP の受信と公開エンドポイント（inbox・webfinger・actor・outbox・nodeinfo・featured/lists） |
| `seiran-federation-worker` | ワーカーエンジンの起動だけ。ジョブの実処理は `seiran-common::jobs` |
| `seiran-atp-repo` | Jetstream 購読（投稿・Like・Repost）、Bsky DM・フォロワー・通知一覧・ブロックのポーリング/監視 |
| `seiran-server` | `--role` に応じて上記を配線して起動する |

`seiran-common` の主なモジュール:
- `auth/local.rs` — ローカル認証（Argon2 + JWT）
- `secrets.rs` — `secrets.toml` の自動生成
- `queue/` — `JobQueue` の InMemory/Redis 実装とワーカーエンジン
- `messaging.rs` — プロセスの外とつながる配信路（ジョブキュー・`StreamHub`・subscribeRepos のイベント）と再利用の検出（`replay_guard`）、停止の合図（`Messaging`、3節）
- `event_bus.rs` — プロセス間ブロードキャスト（Redis Pub/Sub、無ければプロセス内）
- `leader.rs` — 常駐処理の担当決め（advisory lock）
- `jobs/` — 各ジョブの実処理
- `ap/` — AP クライアント・配送・WebFinger・outbox
- `atp/` — MST/リポジトリ、PLC、DID 解決、サービス間認証
- `repository/` — Repository 層。SQL はここにだけ置く（ハンドラ・ジョブ・firehose は型付きのリポジトリ関数を呼ぶ。`tests/sql_style.rs` が検査）
- `storage/` — S3 互換クライアント、ストレージ選択、画像処理
- `streaming.rs` — `StreamHub`（`recipients` 方式とチャンネル方式、`docs/protocols.md` 8節）
- `net.rs` — SSRF 対策込みの HTTP 取得・連合用クライアント
- `id.rs` — Snowflake ID
- `jetstream_control.rs` — Jetstream の購読対象の変更通知

## 2.1 バージョン管理と互換性チェック

frontend と backend は1つのシステムバージョンを共有する。`Cargo.toml` の `[workspace.package].version` と `frontend/package.json` の `version` を同じ値にし、各 crate は `version.workspace = true` で参照する。フロントは `vite.config.ts` の `define` で `__FRONTEND_VERSION__` として埋め込み、`src/version.ts` の `FRONTEND_VERSION` で参照する。

`version` とは別の行に任意のサフィックスを持てる:
- Rust: `[workspace.package].version_suffix`（既定は空）。Cargo の既知フィールドではないので `unused manifest key` 警告が出るが無害。`crates/seiran-common/build.rs` がルートの `Cargo.toml` を直接パースして `SEIRAN_VERSION_SUFFIX` として渡し、`version.rs` の `SERVER_VERSION` が `concat!(env!("CARGO_PKG_VERSION"), env!("SEIRAN_VERSION_SUFFIX"))` で結合する。`seiran-api` に依存しない crate（nodeinfo 等）からも参照するので `seiran-common` に置く。
- フロント: `package.json` の `versionSuffix`。`vite.config.ts` が `version` と結合する。

別行にしているのは、ブランチやフォークでサフィックスだけを変えてもコンフリクトしないようにするため（main で `-dev`、リリースブランチで空、フォークで `-some-fork` 等）。

両者は「対応する対向の最低バージョン」も持つ:
- サーバー: `version.rs` の `SERVER_MIN_PEER_VERSION`（要求するフロントの最低バージョン）
- フロント: `version.ts` の `FRONTEND_MIN_PEER_VERSION`（要求するサーバーの最低バージョン）

サーバーは `middleware::version_headers::attach` で全レスポンスに `x-seiran-server-version`/`x-seiran-server-min-peer-version` を付ける。nodeinfo の `software.version` も `SERVER_VERSION`。

フロントは `api/core.ts` の `request()`/`uploadFormData()` が全レスポンスで `api/versionCompat.ts::checkVersionCompat()` を呼び、「フロントのバージョン ≥ サーバーの最低対向バージョン」と「サーバーのバージョン ≥ フロントの最低対向バージョン」のどちらかが崩れたら `ReloadRequiredDialog` でリロードを促す。比較（`utils/semver.ts`）は `x.y.z` の数値部分だけで行い、接尾辞は無視する（semver の pre-release の順序に従うと、フォークの `1.0.0-some-fork` が最低対向版 `1.0.0` を満たさなくなるため）。閉じると同じセッション中は再表示しない。

LeftNav 左下の「Powered by Seiran」から開く `ServerInfoDialog` は、フロントのバージョンと `SiteMetaContext` の `serverVersion` を表示する。`serverVersion` は起動時の `GET /api/meta` を初期値に、以後はレスポンスヘッダーを `setServerVersionHandler()` 経由で受けて更新するので、デプロイし直すと次の API 呼び出しで表示が変わる。

## 3. 統合バイナリとロール分割

`seiran-server/src/main.rs` の `Role::resolve()` が `--role=xxx` → `SEIRAN_ROLE` → 既定 `All` の順で決める。

| CLI値 | Role | 対応crate | ポート |
|---|---|---|---|
| `all`（既定） | All | 全部 | `SEIRAN_PORT` |
| `api` | Api | seiran-api | `SEIRAN_PORT` |
| `federation` / `inbox` | Federation | seiran-federation-inbox | `SEIRAN_PORT` |
| `worker` | Worker | seiran-federation-worker | なし |
| `firehose` / `atp-repo` | Firehose | seiran-atp-repo | なし |

HTTP を持つロールの待受ポートは既定 3000 で、環境変数 `SEIRAN_PORT`、起動オプション `--port`（`--port=N` / `--port N`）の順に上書きする（`listen_port()`）。指定された値が数値として読めなければ起動を止める（黙って既定のポートで動くと、前段のロードバランサーと食い違ったまま気付けない）。ロール分離構成（`docker-compose.yml`）は各ロールが別コンテナで全員 3000 のままホスト名で振り分ける（`docker/nginx.conf`）ので、`SEIRAN_PORT`・`--port` は使わない。`--port` が要るのは、1台のマシンで複数のロールを同時に立てる動作テストのときだけ。

- **All**（`run_all`）: DB・シークレット・HTTP クライアント・`Messaging` を1回だけ作り、`seiran_api::router().merge(seiran_federation_inbox::router())` を1ポートで待ち受ける。firehose と worker は同じプロセスの `tokio::spawn`。合流後のルーターに `tower_http::trace::TraceLayer` を1枚だけ被せ、全リクエストのメソッド・パス・レイテンシ・ステータスを INFO ログへ出す（サードパーティクライアントがどのパスを叩いて 404/401 になっているか事後に追えるようにするため。他にアクセスログが無い）。パスのみ記録し、`/api/streaming?token=...` 等クエリ文字列に含まれうる JWT はログに残さない。
- **Api / Federation**: それぞれ自分のルーターだけを上記のポートで待ち受ける。
- **Worker**（`run_standalone_worker`）: HTTP を持たずジョブを消費する。
- **Firehose**: Jetstream 購読・Bsky のポーリング・新規アカウントの DID 発行の定時処理だけを動かす。

**プロセス間の共有（`Messaging`）**: ジョブキュー・`StreamHub`（WebSocket へのリアルタイム配信）・subscribeRepos のコミットイベントの3つと、一度しか使えない値（ATP OAuth の DPoP 証明等の `jti`）の再利用の検出（`replay_guard::ReplayGuard`。別のプロセスへ送り直された証明も通さないため）は、`REDIS_URL` があればすべて Redis でプロセス間につなぎ、無ければプロセス内で完結させる。プロセス内で完結するのは `all` を1つだけ動かすときに限られる（split-role では worker が取り込んだ投稿が api の WebSocket に届かず、無停止更新では止める側の未処理ジョブが消える）。`REDIS_URL` を設定したのに繋がらないときは起動しない（黙ってプロセス内に切り替えると上の取りこぼしが起きるため）。配信は `event_bus::EventBus`: 送信を1本のタスクに通して Redis の Pub/Sub へ流し（同じプロセスから出たイベントの順序を保つ）、各プロセス（自分を含む）が購読して手元の購読者へ配る。Redis への送信に失敗したイベントは手元の購読者にだけ配る。

**アクセス中のユーザー（`presence`）**: API へのアクセスと WebSocket の接続中（10秒ごと）に、ユーザーごとの30秒の印を付ける。付けるのは api、読むのは firehose（Bsky の通知一覧を確かめる間隔を決める。`docs/protocols.md`「通知一覧のポーリング」）なので、`Messaging` と同じく `REDIS_URL` があれば Redis の期限つきのキー、無ければプロセス内に置く。消えても間隔が延びるだけなので DB には書かない。

**常駐処理の担当（`leader`）**: Jetstream 購読（投稿・いいね用とブロック監視用）・Bsky DM ポーリング・Bsky フォロワーポーリング・Bsky の通知一覧のポーリング・新規アカウントの DID 発行（「DNS TXT 登録完了待ち」の進行、`docs/protocols.md` 3節）は、複数のプロセスが動いていても1つだけが担当する。担当は PostgreSQL の advisory lock（セッションスコープ、`pg_try_advisory_lock(int4, int4)`。ジョブの重複排除が使う bigint のキーとはキー空間が重ならない）で決め、ロックを持つ接続が切れたら（10秒ごとに確認）担当を降りる。取れなかったプロセスは5秒ごとに取り直すので、担当のプロセスが止まると数秒で引き継ぐ。Redis の有無に依存しない。メディア GC・`car_bytes` の GC は1文の DELETE で完結し、重複しても害が無いので担当を決めない。DID 転入の入力待ちの処理（案内・警告メールと期限切れの打ち切り、API ロールで1分ごと）も担当を決めず、各段階を1文の UPDATE で「自分が担当する転入」として取ることで二重送信を防ぐ（`docs/account_migration.md` 4節）。止まった DID 転入のジョブの積み直し（3分ごと）も担当を決めない（積み直したジョブはロックで重複を防ぐ。`docs/account_migration.md` 3節）。

**停止（graceful shutdown）**: SIGTERM（`docker stop`）か SIGINT を受けると `Messaging::shutdown` を発火し、各部分が手持ちの処理を終えてから止まる。
- HTTP: 新しい接続の受け付けを止め、処理中のリクエストが終わるのを待つ（`with_graceful_shutdown`）。WebSocket（Misskey 互換・Mastodon 互換のストリーミング、subscribeRepos）はハンドラが Close（1012 Service Restart）を送って閉じる。クライアントとリレーは再接続し、新しいプロセスにつながる。
- ワーカー: 取り出しを止め、実行中のジョブが終わるのを最長60秒待つ。取り出していないジョブとリトライ待ちは Redis に残り、次のプロセスが処理する（InMemory では消える）。Redis の `BZPOPMIN` は途中で中断すると取り出し済みのジョブを失いうるので、1秒のタイムアウトで繰り返し、その合間にだけ停止を確かめる。
- 常駐処理: 処理し終えたイベントまでのカーソルを保存し、ロックの接続を閉じて担当を降りる。

DB プールの上限（`DB_MAX_CONNECTIONS` 未設定時）は `db::recommended_max_connections(extra)` が「`available_parallelism()`（HTTP の同時処理の近似。axum/tokio は同時実行数を制限しないので CPU コア数で見積もる）＋ `extra` ＋ 5」を50でクランプして決める（PostgreSQL 既定の `max_connections` 100 を1ロールで圧迫しないため）。All と Worker はジョブワーカー（`DEFAULT_MAX_CONCURRENT_JOBS` = 32並列）を持つので `extra` に32を、他は0を渡す。

同じイメージを `--role` 違いで複数コンテナに分けるか、1コンテナで `all` にするかは運用の選択で、コード上の分岐は `main.rs` の配線だけ。

- `docker-compose.prod.yml`（本番・単騎運用）: 3.1節。
- `docker-compose.yml`（split-role）: `db` / `redis`（ジョブキュー共有に必須）/ `api` / `federation-inbox` / `worker` / `atp-repo` / `frontend` / `nginx`（`docker/nginx.conf`）/ `tunnel`。`config-data` ボリュームで `secrets.toml` を、`work-data` ボリュームで共有作業ディレクトリ（7節）を共有する。`db` はコンテナ内DNSで足りるが、SSH トンネル経由の psql 用に `127.0.0.1:5432`（ループバックのみ）で公開する。`redis` も、ホストで `cargo run` するバックエンドが繋げるよう `127.0.0.1:6379`（ループバックのみ）で公開する（`docker-compose.mono.yml` と同じ）。
- `docker-compose.mono.yml`（単一コンテナ）: `db` / `seiran-server`（role=all）/ `frontend` / `nginx`（`docker/nginx.mono.conf`）/ `docker-gen`（`--scale seiran-server=N` を nginx に反映）/ `redis` / `tunnel`。
- `docker-compose.dev.yml`（開発機）: 全サービスのログは journald ドライバで journal に送る（コンテナを作り直しても遡れる）。`db` / `redis`（mono と同じ名前・ボリュームで、既存データをそのまま使う。ホストの `cargo sqlx`・psql 用に `127.0.0.1` へ公開）/ `seiran-dev` / `frontend-build` / `tunnel`。`seiran-dev`（`docker/Dockerfile.dev`、ホストと同じ Ubuntu）はバイナリをイメージに入れず、ホストの `target/debug`・`frontend/dist`（どちらも読み取り専用）と `config`・`logs`・`work` をマウントして動かす。`cargo build -p seiran-server` のあと `docker compose -f docker-compose.dev.yml restart seiran-dev` で入れ替わる（`target/debug` はディレクトリ単位でマウントする。cargo がバイナリを別の inode で作り直すので、ファイル単体だと古い実体を掴み続けるため）。`.env` は丸ごと渡さず、必要な値だけを `environment` に書く（`TUNNEL_TOKEN` や R2 のキーを seiran-server に見せない）。`127.0.0.1:3000` に公開する。`frontend-build` は `npm run build:watch` の常駐。`tunnel`（cloudflared）は専用ネットワーク `tunnel` に `seiran-dev` と一緒に置き、`db`・`redis`・ホストのサービスへは届かないようにする（Tunnel の転送先は Cloudflare 側のリモート設定で書き換えられうるので、cloudflared が乗っ取られても届く範囲を `seiran-dev:3000` に限る）。`read_only`・`cap_drop: ALL`・`no-new-privileges` で、トークンは引数でなく環境変数で渡す。転送先（ingress）は `http://seiran-dev:3000` にする。
- `cron`（両 compose 共通）: `docker/cron/`（busybox crond）が `docker/cron/crontab` に従い `scripts/backup-db.sh` を毎時48分に実行する。Docker ソケット経由で `db` コンテナの `pg_dump -F custom` を実行し、aws-cli コンテナ（`docker run`）で R2 の `${BACKUP_OBJECT_S3URL}_latest` へ流し込む（引数 `SUFFIX` を渡すと `_latest` を `_${SUFFIX}` にもコピーする）。復元は `scripts/restore-db.sh [SUFFIX]`。同一ホストの他システムのバックアップと負荷が重ならないよう時刻をずらしてある。compose ファイルは `db` を解決できれば足りるので、スクリプトは split-role 構成でも `docker-compose.mono.yml` を参照する。
- `db` は両方とも `docker/Dockerfile.postgres`（`postgres:16-bookworm` に pg_bigm をソースビルド）で、`shared_preload_libraries=pg_bigm,pg_stat_statements` を渡す。`shared_preload_libraries` の変更は postmaster の再起動が要るので、コンテナ再作成までは `pg_stat_statements` ビューが使えない。 プランナ・JIT の設定（`random_page_cost`・`jit` 等）は既定値のまま使い、クエリ側で既定値のまま良いプランになる形にする（`database.md`「タイムラインの候補抽出」）。
- `GET /health`（Api/All のみ、認証不要）: DB に `SELECT 1` できるかで 200/503 を返す外形監視用。マイグレーションと `Messaging` の接続が済んでから待ち受けを始めるので、200 なら新しい版のプロセスがリクエストを受けられる（`deploy.sh` の切り替えの条件）。
- `docker/Dockerfile`（seiran-server）は実プロセスを非 root（`seiran`、uid:gid 10001）で動かすが、イメージの `USER` は root のまま。`config-data`（`/app/config`）には root で書かれた既存ボリュームがマウントされうるが、Dockerfile の `chown` はイメージのレイヤーにしか効かず、空でないボリュームにはイメージの内容がコピーされないため。`docker/entrypoint.sh` が起動のたびに root で `/app/config` と `SEIRAN_WORK_DIR`（共有作業ディレクトリ、7節）を `chown -R seiran:seiran` し、`gosu seiran` で降格して exec する（postgres 公式イメージと同じ構成）。他の書き込み先は `/tmp`（ffmpeg の一時ファイル）だけ。`docker/Dockerfile.frontend` は `node` ユーザーで、書き込みが無いので `USER` を固定している。`db`・`redis`・`nginx`・`cloudflared` は各イメージが自前で降格する。

## 3.1 公開イメージと本番・単騎運用

**公開イメージ**（`docker/seiran/Dockerfile`、Docker Hub `seiranorg/seiran` と `ghcr.io/seiran-sns/seiran`、linux/amd64・linux/arm64）: seiran-server のリリースビルド、ビルド済みのフロントエンド（`/usr/share/seiran/frontend`）、ffmpeg を1つにまとめる。フロントとサーバーは同じコミットからビルドされるので版が常に一致する。コンテナの中で動くのは seiran-server の1プロセスだけで（PID 1 は tini。シグナルの中継と ffmpeg 等の子プロセスの刈り取り）、Web サーバーは入れない。役割は `SEIRAN_ROLE` で選ぶ（`docker/seiran/entrypoint.sh`。root で設定ボリュームの所有権を揃えてから seiran ユーザーで exec する）。
- `all`（既定）・`api`: `SEIRAN_PORT`（既定 3000）で API を受け、フロントエンドも配る（`SEIRAN_FRONTEND_DIR`、下記）。`all` は federation も同じポートで受け、worker・firehose も動かす。
- `federation` / `worker` / `firehose`: seiran-server をその役割だけで動かす。split-role 構成では、前段のロードバランサーが連合のパス（`/inbox`・`/users/`・WebFinger・NodeInfo）を `federation` へ、それ以外を `api` へ振り分ける。
- **フロントエンドの配信**（`seiran-api::handlers::frontend`、`SEIRAN_FRONTEND_DIR` が設定されているとき）: どのルートにも当たらない GET/HEAD に、そのディレクトリの静的ファイルを返し、無ければ SPA の index.html を返す。`/assets/`（ファイル名にハッシュが入る）は `Cache-Control: public, max-age=31536000, immutable` で、無ければ 404（消えた古いビルドの JS に HTML を返すとブラウザが壊れるため）。それ以外は `no-cache`（更新後すぐ新しい版を読ませる）。バックエンドのパス（`/api/`・`/xrpc/`・`/.well-known/` 等）で当たらなかったものは 404（API クライアントに HTML の 200 を返さない）。`/xrpc/` は従来どおり `atproto-proxy` の透過転送へ回す。OGP の元になる index.html もこのディレクトリから直接読む（`FRONTEND_ORIGIN` から取りに行かない）。ローカル開発でも `frontend/dist` を指して使う（8節）。HMR 付きの Vite dev サーバーで確認するときだけ設定しない。
- **アクセスログ**（`seiran-api::middleware::access_log`、`SEIRAN_ACCESS_LOG_DIR`）: 動作ログ（標準エラー、`docker logs` で見る）とは分けて、指定したディレクトリに `access.log.YYYY-MM-DD` で日ごとに書き出し、`SEIRAN_ACCESS_LOG_KEEP_DAYS` 日分（既定 14）残す。未設定なら書かない。形式は nginx の combined に処理時間（秒）を足したもので、nginx 向けの解析ツールでそのまま読める。接続元はクライアントIP（4節。信頼するプロキシが追記した X-Forwarded-For だけをたどるので偽装されない）。パスと Referer にはクエリ文字列を書かない（トークンを含むことがある）。送信バイト数は本文の長さ（前もって分からないストリーミング等は 0）、処理時間はレスポンスヘッダーまで（WebSocket は 101 まで）。書き込みは別スレッドで、詰まったら行を捨ててリクエストを待たせない。1行を1回で追記するので、無停止更新で新旧が同じファイルに書いても行は混ざらない。
- **公開パスの許可リスト**（`docker/seiran/allowed-paths.txt`、イメージでは `/usr/share/seiran/allowed-paths.txt`）: seiran が外部に公開する URL パスを正規表現で列挙したもの。前段（Cloudflare Tunnel の ingress 等）にこのリストの行だけをルールとして登録すると、それ以外のパス（脆弱性スキャン等）は前段で 404 になり、サーバーの回線にも seiran にも届かない。バックエンドは当たらないパスに SPA の index.html を返すので、前段で絞らないとスキャンにも 200 を返す。
  - 書式: `[apex]`（インスタンスのドメイン）と `[subdomains]`（`*.<ドメイン>`。ATP ハンドルの検証）の節に、1行1つの正規表現を書く（`#` の行はコメント）。照合先はパーセントデコード済みのパス（クエリを含まない）で、部分一致なので各行を `^` で始める。文法は RE2（cloudflared が使う Go の regexp）と PCRE の共通部分に限る。各行が `^` で始まるので、節の全行を `|` で繋げば1本の正規表現になる。前段には節ごとにその1本を1つのルールとして登録するか、1行ずつルールにする。どちらも文字列を変えずに登録する（運用側のスクリプトが文字列で突き合わせるため）。
  - 網羅: バックエンドと SPA の全ルート（`.route("...")`・Mastodon 互換のスタブ・`App.tsx` の `path`・管理画面の slug）から作った代表の URL がすべて `[apex]` に当たり、スキャンの定番のパスが当たらないことを `crates/seiran-common/tests/allowed_paths.rs` が検査する。ルートを足して許可リストを直し忘れると CI が落ちる。ルート定義に現れない配信物（`/assets/`・`/twemoji/`）と、他のサーバー・Misskey 系クライアントが Misskey と同じ URL として取りに来るパス（`/manifest.json`・`/robots.txt`・`/url`・`/emojis/`・`/emoji/`・`/avatar/@`）も含める。
  - `/api/` は次の階層（`/api/v1/`・`/api/v2/` はさらに次の階層）までを列挙し、それより下は問わない。全ルートを列挙すると、ルートを足すたびに前段の設定を直すまで版を上げられなくなるため。`/xrpc/` は未実装の NSID も AppView へ中継するので、列挙せず NSID の形で絞る。
  - 前段の設定の書き換えは運用者が行う。seiran-kit の自動更新は、上げる版のイメージから許可リストを取り出して前段の設定と突き合わせ、足りない行があれば更新を見送って運用者に知らせる（読み取りの権限しか持たない）。

**本番・単騎運用**（`docker-compose.prod.yml`）: `db` / `redis`（追記ログで永続化）/ `lb` / `seiran-blue` / `seiran-green` / `cron` / `tunnel`（公開ホスト名の向き先は `http://lb:80`）。`lb` は色の `:3000` へ転送する。アクセスログはホストの `./logs` に書き出す。`seiran-blue`・`seiran-green` は同じ定義（`all`）で、プロファイルに入れてあるので `docker compose up -d` だけでは起動しない。版は `.env` の `SEIRAN_VERSION`。
- 更新は blue-green（`scripts/deploy.sh`）: 動いていない方の色を新しい版で起動し、`/health` が通ったら `lb`（標準の nginx。版の入れ替えでは作り直さない）の向き先 `docker/lb/active.conf` を書き換えて reload し、古い方を `docker stop` する。reload は graceful なので処理中のリクエストは古い方で終わり、新しいリクエストは新しい方にだけ流れる。新しい方が healthy にならなければ止めて終わり、動いている方には触れない。版を戻すのも `SEIRAN_VERSION` を戻して同じ手順。
- 新旧が重なっている間は、ジョブキュー・リアルタイム配信・subscribeRepos を Redis で共有し、常駐処理は片方だけが動く（3節）。同じアクターの ATP コミットが両方で起きても SERIALIZABLE のトランザクションで直列化される（`docs/protocols.md` 6節）。
- 新しい版は起動時にマイグレーションを適用し、古い版はそのスキーマのまま動き続ける。管理者は版を大きく飛ばして更新しうるので、スキーマは互換を保つ範囲のすべての版（1.0.0 以降は同じメジャー版のそれより前のすべての版と、1つ前のメジャー版の最終版。0.x では1つ前の版）が動けるものにし、守れない変更はメジャー版を上げる（`docs/coding_rules.md` 21）。管理者は各メジャー版の最終版を順に経由すれば、どの版からでも更新できる（例: 1.4.2 → 1 系の最終版 → 2 系の最新）。
- 同時に起動した複数のプロセスがマイグレーションを適用するのは1つずつにする（`db::run_migrations`）。sqlx の Migrator 自体の直列化は `pg_advisory_lock` で文の途中のまま待つので、先行側が `CREATE INDEX CONCURRENTLY`（ほかのトランザクションの終了を待つ）を流すと待ち合ってデッドロックになり、待っていた側の起動が失敗する。そこで先に別の advisory lock を `pg_try_advisory_lock` で間隔を空けて取り直し、取れたプロセスだけが Migrator を動かす。
- `lb` は Docker の内部 DNS で毎回名前を引くので（`resolver 127.0.0.11`）、色のコンテナを作り直して IP が変わっても追従する。`active.conf` はファイルを置き換えて書くので、ファイル単体ではなくディレクトリごとマウントする。

**リリース**（開発機、`scripts/release.sh`）: `Cargo.toml` の版（と `frontend/package.json` の一致）を確かめ、未コミットの変更が無く push 済みであることを確かめてから、linux/amd64・linux/arm64 のイメージを両方のレジストリへ `<版>` と浮動タグ（`<メジャー>`・`<メジャー>.<マイナー>`・`latest`。版に接尾辞があるときは付けない）で push し、git タグ `v<版>` を付けて push する。

**版上げの承認**（`.github/workflows/bump.yml`、`.github/scripts/manual-bump.sh`）: main の CI が通り、main がリリース済みの版（タグ `v<版>`）より進んでいれば（auto-merge で入った Dependabot の修正を除く。そちらは下の自動リリース）、リビジョン桁を上げるジョブを Environment `bump-review`（必須の承認者を設定。無いと承認を待たずに版が上がる）の承認待ちにする。開発機での画面・動作確認が済んだら GitHub の Actions で承認すると、その時点の main の版を上げて GitHub App のトークンで push し、その push の CI が公開イメージを出す。承認待ちは concurrency のグループ `bump-review` で常に最新の1件だけにする（承認すればその時点の main を出すので古いものは要らない）。自動の版上げ（グループ `bump`）とグループを分けるのは、承認待ちの間にセキュリティ修正のリリースを止めないため。版上げのコミット自身の CI はタグを付けた後なので承認待ちを作らない。承認した時点で main の版がまだリリース前、またはリリース済みの版から main が進んでいない（承認待ちの間に別の版上げが出した）なら何もしない。承認待ちを Reject した・期限（30日）が切れた後は、手動実行（workflow_dispatch、main のみ）で出し直す。

**自動リリース**（`.github/workflows/ci.yml` の `image-build`・`image-publish`）: main への push で、そのコミットについて `scripts/release.sh` と同じことを行う。両方のレジストリに `<版>` のタグが既にあればビルドしない（版を上げていないコミットでは何もせず、既存の版を別のコミットのイメージで上書きしない。判定は `.github/scripts/image-targets.sh`）。片方にだけ無ければ、無い方にだけ push する。タグは `scripts/release.sh` と同じで、`<版>`（例 `0.2.63`）は不変（Docker Hub で `^\d+\.\d+\.\d+(-.+)?` をイミュータブルに設定）、浮動タグ `<メジャー>`（`0`）・`<メジャー>.<マイナー>`（`0.2`）・`latest` は push のたびにその系列の最新版へ上書きする。main からしかリリースしないので、push する版は常にその系列の最新になる。浮動タグ `<メジャー>` は、管理者がメジャー版の最終版を経由して更新するときの目印にもなる。linux/amd64 と linux/arm64 は、それぞれのアーキテクチャのランナー（`ubuntu-latest`・`ubuntu-24.04-arm`）でネイティブにビルドする（QEMU のエミュレーションでは Rust のリリースビルドが何倍も遅くなるため）。待ち時間を減らすため、`image-build` はアーキテクチャごとに検査ジョブと並行してビルドし結果を GitHub Actions のキャッシュに置くだけにし、`image-push` が全ジョブ成功後に同じビルドをキャッシュから再現してタグを付けずに digest だけで両方のレジストリへ push し、`image-publish` が2つのアーキテクチャのイメージを1つのインデックスにまとめて版のタグを付ける（`.github/scripts/image-merge.sh`。片方のアーキテクチャが欠けていれば版のタグを付けない。`<版>` は後から直せないため）。キャッシュが消えていれば作り直すだけで、検査を通っていないイメージは出ない。`image-build` は、ビルドしたイメージの OS パッケージ（apt で入れたもの）のうち修正版のある脆弱性を Trivy で調べ（`.github/scripts/image-vulns.sh`。Trivy は `.github/actions/setup-trivy`）、1件でもあれば実行環境の段（Dockerfile の `runtime`）だけキャッシュを使わず、ベースイメージも取り直して1度だけ作り直し、キャッシュへ書き戻す。apt の層はベースイメージのダイジェストが変わらない限りキャッシュから再利用され、その間に出た Debian のセキュリティ更新を取り込まないため。作り直した後は検査しない（残るものは Debian 側の修正待ちで、何度作り直しても変わらない）。検査で見つかっても、検査できなくてもリリースは止めない（止めても、公開中のもっと古いイメージが使われ続けるだけのため）。Rust とフロントの依存は Trivy では見ない（イメージにロックファイルが入らない）。それぞれ `cargo audit`・`npm audit` が見る。Dockerfile（`docker/seiran/Dockerfile`・`docker/Dockerfile`）は cargo-chef で依存クレートのビルドを自前のクレートと別のレイヤーに分け、そのレイヤーを同じキャッシュから再利用する。target/ を `--mount=type=cache` に置く方式は、使い捨ての builder で動く CI では毎回空になり GitHub Actions のキャッシュにも保存されないため、コードを変えるたびに依存をすべてビルドし直すことになる。cargo-chef はワークスペースのクレートの版を伏せて依存の一覧を作るので、版上げだけのコミットでも依存のレイヤーは再利用され、依存を変えたときだけ作り直す。キャッシュはアーキテクチャごとの scope `release-image-<アーキ>` に上書きで置き（mode=max）、リポジトリのキャッシュ上限を超えると古いものから消えるので、増え続けることはない。Docker Hub はシークレット `DOCKERHUB_USERNAME`・`DOCKERHUB_TOKEN`、GHCR は `GITHUB_TOKEN`（`packages: write`）で push する。手動実行（workflow_dispatch）もできる。

**リリースの告知**（`ci.yml` の `announce`、`.github/scripts/announce.sh`。投稿の共通処理は `seiran-api.sh`）: `image-publish` がイメージを push したら、その版を seiran のサーバーへ公開投稿する。告知先はシークレット `ANNOUNCE_TARGETS` に「サーバーの URL とトークン」を空白区切りで1行1組書き（空行・`#` の行は無視）、告知先を増やすときは行を足す。投稿は Mastodon 互換 API（`POST /api/v1/statuses`）で、トークンは告知用アカウントの設定「アプリトークン」で発行する（パスワード変更で失効するので、そのときは発行し直す）。本文は版、前の版のタグとの差分リンク、イメージ名。前の版は、版の順で今の版のすぐ前のタグ（数値部分が同じなら接尾辞の無い版が最も新しく、接尾辞どうしは末尾の数字を切り出して `alpha < alpha9 < alpha10 < beta < beta1 < RC1` と比べる。git の `version:refname` は `1.0.0-RC1` を `1.0.0` より新しく並べるので使わない）。1つの告知先で失敗しても残りには投稿し、失敗があればジョブを失敗にする（イメージは出た後なのでリリースは取り消さない）。

**依存の脆弱性修正の自動リリース**: 勧告が出た依存の修正は、人を介さずに公開イメージまで進む。全面的な依存更新はサプライチェーン攻撃の入口を広げるので行わず、勧告が示す修正版への更新だけを対象にする。
- 修正 PR は Dependabot security updates（リポジトリ設定で有効化。version updates は使わない）が作る。勧告ごとに、脆弱性が直る最小の版へ上げる。
- GitHub の勧告データベースに載らない cargo の勧告（RUSTSEC だけのもの）は Dependabot のアラートも PR も出ないので、`.github/workflows/audit.yml` が `.github/scripts/audit-fix-cargo.sh` で直す。cargo audit が見つけた、修正版のある crate を `cargo update -p <crate>@<版>` で Cargo.lock だけ更新し（Cargo.toml の指定範囲は超えない）、更新後の cargo audit で実際に消えた勧告があれば、ブランチ `audit/cargo-lock` へ push して main 向けの PR を作り（あれば更新し。同じ Cargo.lock なら push し直さず、8時間ごとに CI を回さない）、GitHub App のトークンで auto-merge を設定する。コミットの件名は `fix(deps-audit):` で始め、bump.yml の classify がこれを Dependabot の修正と同じ自動の版上げとして扱う。サプライチェーン攻撃（公開直後の悪意ある版を取り込む）を避けるため、更新で入る版が crates.io で公開から3日（`MIN_AGE_DAYS`）以上たっているかを確かめる。通常モードで3日未満の版が混じるなら Cargo.lock を戻し、precise モードで作り直す: 脆弱な crate を勧告の修正版のうち最小のもの（`audit-precise-version.mjs`）へ `cargo update --precise` で上げる。勧告が示した版は公開からの日数に関わらず取り込む（攻撃者の版なら勧告は出ない）。ただし、それに伴って入る勧告に無い依存（間接依存）に3日未満の版があれば PR にせず見送り、その旨を DM で知らせる（3日たてば次の監査で自動で進む。公開日時を引けない版も3日未満として扱う）。更新後の cargo audit に、更新前に無かった勧告が増えるときも（再解決で参照先が古い版に切り替わりうるため）PR にせず見送って DM で知らせる。PR を待っている間の勧告は、作って24時間以内の auto-merge 付き PR が直す分に限って下の DM から除く（それを過ぎても入らない PR は CI の失敗等で止まっているので、通知に戻す）。範囲外の更新が要る勧告・更新しても消えない勧告は直さず、DM で人に知らせる。
- `.github/workflows/dependabot-auto-merge.yml` が、勧告（GHSA）に紐づく PR に auto-merge を設定する。紐づけは `dependabot/fetch-metadata` の alert-lookup で引き、引けない場合（間接依存の lockfile だけの更新等）は、開いている Dependabot アラートの `dependabotUpdate.pullRequest`（GraphQL。Dependabot がそのアラートのために作った PR）がこの PR を指していれば同じ勧告の修正として扱う。メジャー更新も本番用の依存も含める（修正がメジャー版にしか無いとき人の判断を待つ間は脆弱性が開いたままになり、E2E で見えない不具合、たとえば実際の外部サーバーとの連合の不具合を出すおそれより、ゼロデイ攻撃を受け続けるおそれのほうが重いため）。PR の作成者とイベントを起こした者の両方が Dependabot であることを求め、人がコミットを足した PR は自動でマージしない。人が立てた PR には何もしない（フォークからの PR にはシークレットも渡らない）。main のルールセットが CI の通過を必須にしているので、マージは CI 成功後になる。それ以外の Dependabot PR は人が判断する。
- `.github/workflows/bump.yml` が、Dependabot の修正で main の CI が通ったらリビジョン桁を上げて main へ push する（`.github/scripts/security-bump.sh`）。auto-merge（squash でコミットの作者が Dependabot のまま）で入った修正は自動で上げる。人がマージした Dependabot の PR は、ほかの人のマージと同じく版上げの承認待ちになる（上の「版上げの承認」）。その push の CI が公開イメージを出す。版上げを PR に含めずマージ後に直列で行うのは、複数の修正 PR が同時に来ても版の行で衝突させないため。イメージの中身が変わらない修正（Cargo.lock とフロントの本番依存が変わらない、開発用依存・E2E の依存だけの修正）、main の版がまだリリース前（タグ `v<版>` が無く、その版のリリースに修正が含まれる）、リリース済みの版が既に修正を含む、のいずれかなら版を上げない。
- auto-merge の設定と版上げの push は GitHub App（シークレット `RELEASE_APP_CLIENT_ID`・`RELEASE_APP_PRIVATE_KEY`。Dependabot が起こすワークフローは Dependabot シークレットしか読めないので両方に登録する）のトークンで行う。`GITHUB_TOKEN` によるマージや push では後続のワークフローが起動しないため。App は main のルールセットの例外にする。
- `.github/workflows/image-rescan.yml` が毎日、公開中の `latest` の OS パッケージを Trivy で調べる。Debian のセキュリティ更新はイメージを出した後にも出るので、出した時点で問題が無くても古くなっていく。修正版のある HIGH 以上の脆弱性があれば、`latest` と同じコミット（イメージのラベル `org.opencontainers.image.revision`）から、実行環境の段だけキャッシュを使わずにアーキテクチャごとに作り直して調べ直し、作り直すと消えるもの（脆弱性 ID とパッケージの組で比べる）があればリビジョン桁を上げて main へ push する（`.github/scripts/image-rescan-bump.sh`。版上げの共通処理は `revision-bump.sh` で `security-bump.sh` と共有）。その push の CI が、その時点のパッケージで新しい版を出す。作り直したイメージそのものは出さない（`<版>` は不変）。作り直しても消えない（Debian 側の修正待ち）なら版を上げない。新しい版を出しても中身が変わらないため。main の版がまだリリース前なら、その版のリリースが新しいパッケージで出るので上げない。main のリリース済みの版が検査した版と違えば（検査の後にリリースがあった）上げない。HIGH 以上に絞るのは、Debian の小さな修正のたびにリリースと告知が出るのを避けるため（版を上げたリリースには、`image-build` の作り直しで深刻度を問わずその時点の修正がすべて入る）。版上げの push は `bump.yml` と同じ GitHub App のトークンで行う。
- `.github/workflows/audit.yml` が8時間ごとに、自動では直せなかったものを集めて seiran の DM で知らせる（`.github/scripts/audit-report.mjs`・`audit-notify.sh`）。勧告はコードを変えなくても後から出るため、push 時の CI とは別に回す。集めるのは、Dependabot のアラートを読めないこと（Dependabot alerts が無効・App の権限不足等。自動修正の仕組み全体が止まっているため）、開いたままの Dependabot アラート（修正版が無い・最小限の更新では届かない・PR が人の判断待ち。作られて2時間以内のものは自動の修正が進行中でありうるので除く）、auto-merge の付いていない Dependabot の PR、cargo audit とフロントの本番依存の npm audit（high 以上）のうち同じ勧告のアラートが無いもの（GitHub の勧告データベースに載らず Dependabot が扱えない勧告）。DM は告知アカウント（`ANNOUNCE_TARGETS`）の最初の行から、リポジトリ変数 `NOTIFY_DM_TO` 宛てに送る。同じ内容を毎回送らないよう、送った一覧のハッシュを Actions のキャッシュに残し、変わったときだけ送る（全部解消したら記録を消し、再発したら改めて送る）。対応が必要なものが残っている間はワークフローを失敗にする（DM を送るステップとは別の最後のステップで失敗させ、DM の送信失敗と見分けられるようにする）。リスクを受け入れて残す勧告は、Dependabot のアラートを Dismiss すれば対象から外れる。
- CI の `npm audit` はフロントの本番依存だけを検査する（`--omit=dev`）。開発用依存（vite・vitest・eslint 等）はビルド・テスト時にしか動かず外部入力も渡らないので、その勧告で CI を止めない。

## 4. 認証

認証の実体はローカル ID/PW（`auth::local::LocalAuthProvider`）の JWT だけで、MiAuth・Misskey 互換・Mastodon 互換 OAuth はその発行・受け渡しの窓口。外部認証プロバイダ連携は無い。

- パスワード: Argon2（既定パラメータ、`OsRng` の salt）
- トークン: HS256 の JWT。`sub` は `"local|{user_id}"`。自社ログイン（`generate_token`）は `exp` を持たず無期限で、失効は個別の無効化（`app_tokens.revoked_at`）と一括失効（`users.token_valid_after`）で管理する。secret は `secrets.toml` の `jwt_secret`。クレームの `iat` が `token_valid_after` より前なら `extract_auth` が拒否する。パスワード変更・リセット・「全セッションからログアウト」で `token_valid_after` を現在時刻にする。アプリトークン（MiAuth・OAuth・設定画面発行）は JWT ではなく、Misskey と同じ32文字の英数字ランダム文字列で、`app_tokens.token_hash`（sha256）で照合する（`authenticate_bearer`。WebSocket のクエリ・multipart のフィールドで渡された値も同じ経路）。`iat` の代わりに `app_tokens.created_at` を `token_valid_after` と比べる。JWT 形式で発行済みのアプリトークンも引き続き有効。`iat` の無い古いトークンは `token_valid_after` 未設定なら有効（導入時の強制全ログアウトを避けるため）。`extract_auth` は `exp` を無視してデコードする（`verify_token_ignoring_exp`）ので、以前の `exp` 付きトークンも有効。

**レート制限**:
- ログインと TOTP 検証は、暗号鍵を pepper にした keyed hash だけを `auth_attempt_log` に保存し、同一識別子に対する資格情報、同一資格情報に対する識別子を既定10分・5種類までに制限する。ウィンドウの起点は「10分前」「直近のパスワードリセット完了」「直近のログイン成功（`users.last_login_success_at`）」の最も新しい時刻で、ログイン成功で数え直しになる。拒否が同一IPで10分に5回起きると24時間 `auth_ip_blocks` で遮断する。
- 各値・Turnstile 鍵・登録のIP制限（既定60分・5件）は `site_settings` で管理する。Turnstile を設定すると登録（`register`・メール確認の申請）で Siteverify を必須にする。ログインには課さない（同じ ID/PW を受け付ける ATP の `createSession` には付けられないので、総当たり対策は両経路共通の上記回数制限が担う）。Turnstile のトークンは Siteverify を1回通ると使用済みになるため、フロントは送信が失敗するたびにウィジェットをリセットして新しいトークンを取り直す。
- **受付停止**（`site_settings.registration_closed`、既定 false）: 管理者が新規登録・転入を止めるスイッチ。ONの間、下記の各段階が `403 REGISTRATION_CLOSED` で拒否される（ユーザー数上限より優先して判定。`/api/meta` は `registrationClosed`、フロントの案内も同様に優先表示）。
- **ユーザー数上限**（`site_settings.max_user_accounts`、既定100、0なら無制限）: Bluesky 公式が制限解除前の PDS に課す DID 数上限に合わせるためのもの。数えるのは退会済み・凍結済み・DID 転出済みを含む全ローカルアカウント（`actor::count_local_accounts`。公式がどの状態まで数えるか不明なため最も保守的に数える）。カウントが上限以上なら、新規登録の `register`・メール確認の `verify-email` と `verify-token`・転入の `migration/start` と `submit-plc-token`（不可逆な PLC 提出の前。提出済みの再入は通す）が `403 ACCOUNT_LIMIT_REACHED` で拒否される（受付停止と同じ段階）。`/api/meta` は `accountLimitReached`（Misskey 互換の `disableRegistration` と `features.registration`、Mastodon の `registrations` も連動）を返し、フロントの登録・転入フォームは入力欄の代わりに案内を表示する。初期管理者の `setup` は対象外。判定は登録の冒頭で行うだけなので、並列登録で上限をわずかに超えることはありうる。
- クライアントIPは `ClientIp`。TCP の接続元（`ConnectInfo`）から出発し、接続元が信頼するプロキシ（`TRUSTED_PROXIES`、既定はループバックとプライベートアドレス）なら `X-Forwarded-For` を右から左へたどって、信頼するプロキシでない最初のアドレスをクライアントとする。XFF の各段は受け取ったプロキシが接続元を末尾に追記したものなので、信頼するプロキシが書いた右側だけが信用でき、それより左（クライアントが自由に書ける）は読まない。接続元が信頼するプロキシでなければヘッダーを一切見ない。`X-Real-IP`・`CF-Connecting-IP` はどの段で付いたかを確かめられないので見ない（Cloudflare のエッジも XFF の末尾に接続元を追記する）。たどり切っても信頼するプロキシしかいない（インフラ内から来た）リクエストと、接続元が分からないリクエストは `None` で、IP 系制限は素通り。nginx はどの段も `$proxy_add_x_forwarded_for` で追記するだけにする。
- ロール別の上限（`rate_limit.rs` の `role_limit`、値は `site_settings`）: `user`/`emoji-editor`（と制限ロール `silence`/`quarantine`）はメンション・返信・引用の宛先（DM除く）1時間30人、投稿1時間30通、新規フォロー24時間100人、リスト5本・各50人、検索1時間10回（スクロールのページングは数えない）、アップロード1ファイル10MB。`quarantine` は新規フォローだけ独自の上限（24時間10人、`follow_rate_limit_max_quarantine`。働きかけ先を広げにくくするため）を持ち、他は user と同じ。`moderator` は投稿100通・フォロー300人・リスト30本/300人・検索50回・50MB。`admin` は対象外で API 全体の上限100MBだけ。
- **制限ロール**（`seiran-api::role_restriction`）: `silence` はパブリック投稿ができない。public を求められたらひかえめ（`unlisted`）へ黙って読み替える（リポスト・ATP クライアントからの投稿も同じ。外部クライアントの投稿を失敗させないため。Misskey 互換 API の `/api/i` は `isSilenced: true` を返す）。`quarantine` は silence に加え、自分をフォローしていない（`follows.status = 'accepted'` でない）相手への返信・引用・メンション・リアクション・DM を `403 INTERACTION_RESTRICTED` で拒否する。リポストは許す。相手が admin/moderator なら許す（調停者からの連絡に応答できなくなるため）。リモート宛てのメンション表記は自分のフォロワーの中から探し、見つからなければ（未知の相手も）拒否する。ATP クライアントの `createRecord` 系では reply/quote の AT URI・mention facet の DID・本文のメンション表記で判定し、汎用経路でコミットする `app.bsky.feed.like` も同じ制限をかける。ネイティブ API・Misskey/Mastodon 互換 API は `notes::create_note`/`create_reaction` を通るので同じ判定になる。`quarantine` の投稿はハッシュタグタイムライン（とその購読チャンネル）にも出さない（本人には出す）。判定は投稿時ではなく現在のロールで行うので、解除すれば過去の投稿も出る。ハッシュタグで探したい人には検索画面がある。
- **拒否サーバー**（`seiran_common::denied_host`、管理画面「サーバーブロック」）: SPAM アカウントが際限なく生えるサーバーからの SPAM の波を防ぐための、弱いサーバーブロック。登録したホストとそのサブドメインに属するリモートアクター（Fedi は actor URI の `domain`、ATP は DID ドキュメントの PDS ホスト `actors.pds_host`）を、ローカルユーザーの `quarantine` と同じように受信側で扱う。そのサーバーにフォロー関係を持つローカルユーザーの交流は止めない。
  - **投稿**: ローカルの誰かがフォロー（承認済み）しているか、いずれかのリストのメンバーである（`actor_is_locally_followed`）相手のものだけを受け取る。直接配送・リレー転送・Jetstream のいずれでも同じ。
  - **働きかけ**: 返信・引用・メンション・DM・リアクション・投票は、宛先のローカルユーザー本人が相手をフォローしているときだけ受け取る。投稿の場合は、該当しない宛先が1人でもいれば投稿ごと捨てる（quarantine ならその投稿自体が作れないため）。リポストは働きかけに数えない（quarantine も許している）。
  - **フォロー**: Fedi では、相手をフォロー（申請中を含む）していなければ自動で `Reject` を返し、通知もしない。フォローを足がかりにした通知の連打を防ぐため（quarantine の厳しめの新規フォロー上限に当たる措置）。既に承認済みのフォロワーからの再送は通常どおり受ける。ATP のフォローは断れないので、記録だけして通知しない。
  - **自動取得**: 受信処理が返信先・引用元・リポスト対象を解決するとき、拒否サーバーの投稿は取りに行かず、取得済みで投稿者がローカルからフォローされている場合だけつなぐ（`deny::passive_reference_allowed`）。未取得の参照は `pending` のまま残る。「開く」や取得ボタンなどユーザーの能動的な取得はこの制限を受けない。
  - **表示**: グローバルタイムライン・ハッシュタグタイムライン（と購読チャンネル、`ChannelScope.kept_off_public_feeds`）に出さない（`actor_is_kept_off_public_feeds`）。検索・リスト・ホーム・プロフィールには出す。クエリ時に判定するので、登録前に受け取った投稿も外れ、解除すれば戻る。
  - **送信**: こちらからの配送は通常どおり。
  - 受信を捨てるときも HTTP は 202 で受け取る。リレー経由で 4xx を返し続けると、購読ごと切られるため。
  - 判定のホスト一覧はプロセス内に30秒キャッシュする（受信のたびに DB を引かないため）。保存したプロセスはすぐ捨てる。ATP アクターの PDS ホストは、拒否ホストが1件以上あるときだけ受信時に解決し、1日ごとに解決し直す。保存時には、取り込み対象（フォロー・リスト）の ATP アクターのうち未解決のものを裏で一括解決する。
  - 全く信頼できないサーバーとの通信を断つ、より強いブロック（「封鎖」）は持たない。
- **リポスト・リアクションの連打対策**: 取り消しと付け直しを繰り返すと、そのたびに相手へ通知と AP/ATP の配送が飛ぶ。送信元と受信側の2段で抑える。
  - **送信元**（`seiran-api::interaction_cooldown`）: 同じポストのリポスト、同じポストへの同じリアクションは、前回から10秒経つまで `429 REPOST_COOLDOWN`/`REACTION_COOLDOWN`（`Retry-After` 付き）で拒否する。取り消しは止めない。絵文字を続けて付けて文にする使い方があるので、リアクションは絵文字ごとに数える。検証をすべて通った後（リポストは INSERT 直前）で数えるので、弾かれた操作でクールダウンは始まらない。記録はプロセス内の `DashMap`（`AppState::interaction_cooldown`）だけで、API プロセスが複数ある構成ではプロセスをまたいだ連打をすり抜けうるが、その分は受信側の抑制で吸収する。ネイティブ API・Misskey/Mastodon 互換 API はいずれも `create_note`/`create_reaction` を通るので同じ判定になる。フロントも同じ10秒をモジュール単位で持ち（`lib/interactionCooldown.ts`）、再リポストボタンを無効にし、同じ絵文字の再リアクションは送らずにエラーを出す。
  - **受信側**（`NotificationRepository::insert`）: 同じ宛先・同じ通知元の同じ働きかけ（リポストは同じ元ポスト、リアクションは同じポストへの同じ内容）の通知が5分以内（`NOTIFICATION_REPEAT_SUPPRESS`）にあれば、通知を作らない（`docs/protocols.md` 8節）。リモート（Fedi/Bsky）発の連打には送信元のクールダウンが効かないため。

**二段階認証**: 方式は認証アプリ（TOTP）とメール（`users.email_2fa_enabled`、SMTP 設定済みのときだけ働く）で、どちらか一方でも有効なら二段階目を求める。パスワード検証後に5分有効な用途限定 JWT を受け取り（メール方式ならこの時点で6桁コードをメールする。30秒以内に送り済みなら送り直さない）、`POST /api/auth/totp/verify` で通常 JWT を得る。コード入力欄は1つで、認証アプリの6桁コード・メールの6桁コード・リカバリーコードのどれでも受理する。この判定とコード照合は Web ログインと ATP の `createSession` が共通の `two_factor` モジュールで行う。メールコードは一致したときだけ消費し、不一致では消さない（打ち間違いで失効させない。総当たりは TOTP と同じ種類数制限で防ぐ）。「このデバイスで二段階認証は不要」を選ぶと、ブラウザが持つランダムなトークン（DB には SHA-256 のみ、`user_trusted_devices`、期限なし）を発行し、以後のパスワードログインでそのトークンが有効なら二段階目を省く。パスワード変更・全セッション失効・二段階認証の無効化（本人・メール解除・管理者）で記憶したデバイスをすべて解除する。パスキーと ATP はこの記憶の対象外。用途限定 JWT はクレーム形状が違い、一般 API には使えない。TOTP のシークレットは AES-256-GCM で暗号化、リカバリーコードは Argon2 ハッシュのみ保存する。両方失ったら、用途限定 JWT から登録メールへ1時間有効な解除リンクを送り、ワンタイムトークンの消費時に TOTP 設定を消す。管理者はユーザー管理で TOTP 状態とパスキー数を見て、TOTP を強制解除できる。

**パスキー**: WebAuthn の RP（RP ID は `LOCAL_DOMAIN`、origin は既定 `https://{LOCAL_DOMAIN}`、ローカル/E2E のみ `WEBAUTHN_ORIGIN` で上書き）。登録は resident key 必須・プラットフォーム認証器限定（`start_google_passkey_in_google_password_manager_only_registration`）で discoverable credential として保存するので、USB セキュリティキーは使えないが、ログイン画面で ID 入力なしにログインできる（`start_discoverable_authentication`/`identify_discoverable_authentication`）。チャレンジは `passkey_challenges` に保存し、5分で失効、完了時に原子的に削除する（認証開始時はユーザー未確定なので `user_id` は NULL 可）。成功時は署名カウンター等を更新して通常 JWT を発行する。パスキー自体がフィッシング耐性を持つので、パスワードと TOTP は求めない。

**Google 認証（OpenID Connect）**: ログイン・新規登録・紐付けの3用途。client id / secret は各インスタンスの管理者が `site_settings`（`google_client_id`/`google_client_secret`）に登録し、両方あるときだけ `/api/meta` の `googleLoginEnabled` が真になってログイン・登録画面にボタンが出る（Apple は未対応。DID 転入の画面には出さない）。認可コードフロー + PKCE（S256）で、`POST /api/auth/google/start`（紐付けは認証付きの `POST /api/account/google/start`）が返す URL へブラウザが遷移し、`GET /api/auth/google/callback`（Google の「承認済みのリダイレクト URI」は `https://{LOCAL_DOMAIN}/api/auth/google/callback`）が結果に応じてフロントエンドへリダイレクトする。state・nonce・verifier は `oidc_flows`（10分、一度だけ消費）。ID トークンは Google のトークンエンドポイントから TLS で直接受け取るので署名検証は省き、発行者・宛先（client id）・有効期限・nonce と `email_verified=true` を検証する（確認済みでないメールアドレスは拒否する。メール実在確認を省く根拠だから）。
- **ログイン**: 紐付けのキーは `sub`。未紐付けなら `GOOGLE_NOT_LINKED`（メールアドレスが一致するユーザーがいても自動では紐付けない）。紐付け済みなら `user_oidc_links.email` を最新値に更新し、一回限りのチケット（`/login?google_ticket=`）を介して通常のログインと同じ応答（トークン + ユーザー情報）を返す。トークンを URL に載せない。二段階認証は求めない（Google 側の認証を信頼する。パスキーと同じ扱い）。退会済みは入れない。
- **新規登録**: 連携済みの `sub` で登録を始めたときは、登録ではなくログインとして扱い（登録の受付停止にも左右されず、`google_notice=ALREADY_LINKED` を付けてログインのチケットを渡す。画面はトーストで知らせる）、アカウントは作らない。未連携なら、通常登録と同じ制限（受付停止・ユーザー数上限・IP 作成数制限）に従う。コールバックでメールアドレスの使用状況を確かめたあと、ユーザー名を決める画面（`/signup/google?ticket=`）を挟み、`POST /api/auth/google/register` が Google のメールアドレスをそのままユーザーのメールアドレスにしてアカウントを作る（メール実在確認・Turnstile・パスワードは不要。利用規約同意と生年月日は通常登録と同じ）。
- **紐付け・解除**: 設定画面（`/settings/account`）から1ユーザー1つまで。外してもよい（最後のログイン手段になっていても、パスワードリセットで入れるため制限しない）。
- **メールアドレスの衝突規則**: 「他ユーザーのメールアドレスとして登録済みの Google アカウントは紐付けられない」「紐付け済みの Google アカウントと同じメールアドレスでは、新規登録も他ユーザーのメールアドレス変更もできない」（紐付けた本人は自分のアドレスへ変更できる）。比較は大文字小文字と `googlemail.com`↔`gmail.com` を吸収し、ドットと `+tag` は別アドレスとして扱う。ログイン時の更新は規則を破ってよく、DB の一意制約では表せないため、書き込む側が SERIALIZABLE + 直列化失敗のやり直しで守る（`docs/database.md`）。

**MiAuth**: `GET /miauth/:session_id`（認可ページ）→ `POST /api/miauth/:session_id/authorize`（要 Bearer、無期限の32文字ランダムトークンを発行）→ `POST /api/miauth/:session_id/check`（クライアントがポーリング）。セッションはプロセス内メモリ（`AppState.miauth_sessions`）。発行したトークンは `app_tokens` に記録し、設定画面で無効化するまで有効（Misskey クライアントは「取り消すまで有効」を前提にしている）。

**Mastodon 互換 OAuth**: `POST /api/v1/apps`（クライアント登録、`oauth_apps` に永続化）→ `GET /oauth/authorize`（検証して SPA の `/oauth-connect` へ）→ `POST /api/oauth/authorize`（要 Bearer、認可コードを発行）→ `POST /oauth/token`（コードを MiAuth と同じ無期限ランダムトークンに交換し `app_tokens` に記録）。詳細は `docs/protocols.md` 7.1節。リバースプロキシは `/oauth/` 配下を API へ、`/oauth-connect` をフロントへ送る（nginx・vite の設定）。

**Misskey 互換**: `middleware::misskey_auth_bridge` が JSON ボディかクエリの `i` から `Authorization: Bearer` を合成する（既存のヘッダーを優先）。multipart（`drive/files/create`）は対象外なので、ハンドラが multipart の `i` を読む。

**DID 転入中の認可**: 転入フロー（`docs/account_migration.md`）は `submitPlcOperation` 成功までアカウントが無いので、ランダムトークンのハッシュを `at_migration_requests.request_token_hash` に保存し、生値を1回だけ返して、以降は `X-Migration-Token` で認可する。成功と同時に通常の `AuthResponse` を返す。トークンを失った利用者のために、ログイン（アカウントが無く、識別子とパスワードがアカウント未作成の転入と一致したとき）と案内メールの再開リンク（`POST /api/migration/resume`）がトークンを発行し直す（それまでのトークンは無効になる。`docs/account_migration.md` 4節「途中の転入への復帰」）。

**転出元 API の認可**: `com.atproto.identity.*`/`server.checkAccountStatus`/`deactivateAccount` は ATP の accessJwt（`verify_atp_access_token`）で認可し、トークンの DID のアカウントだけを操作する（本文の DID は信用しない）。PLC 操作と `deactivateAccount` はメインパスワードでログインしたセッション（JWT の `privileged`）に限る（アプリパスワードを渡した第三者に DID を乗っ取らせないため）。DID 転出済み（`did_moved_out_at`）のアカウントは、書き込み系ハンドラ（投稿・リアクション・リポスト・フォロー・リスト・DM）が `require_not_did_moved_out()` を明示的に呼んで拒否する（凍結の判定と違い自動ではない）。読み取りは影響しない。

### API エラーレスポンス方針
`ApiError` は `{"code": "ERROR_CODE"}` を返す（平文は返さない）。Misskey 互換エンドポイントは `error: {code, message}` も付ける（`message` は `code` と同じ文字列。人間向けの文言はフロントの責務）。フロントの `getErrorMessage()` が `i18n/locales/{lng}/errors.json` で翻訳する（未知のコードは 5xx なら「サーバー応答なし」、それ以外はコード付きの汎用文言）。トークン失効（401 かつトークン保持中）なら `setUnauthorizedHandler()` 経由で自動ログアウトしてログイン画面へ誘導する。

## 5. ジョブキュー

`seiran-common::traits` に `Job`（enum）と `JobQueue` trait（`enqueue`/`enqueue_retry`/`dequeue_blocking`）を定義する。`WorkerEngine` は trait だけに依存する。

**バックエンド**（`create_job_queue`、3節の `Messaging` が作る）: `REDIS_URL` があれば `RedisJobQueue`（優先度付き Sorted Set + `BZPOPMIN` + Lua による遅延リトライの昇格）、無ければ `InMemoryJobQueue`。`RedisJobQueue` は投入用（`ConnectionManager`、自動で再接続する）と `BZPOPMIN` 専用の占有接続を分けて持つ。占有接続は自分では張り直さないため、`BZPOPMIN` が失敗したら捨てて次の取り出しで張り直す（そうしないと Redis の再起動後、投入だけが成功し続けて取り出しが止まったままになる）。

**主なジョブ**:
| Job | 用途 | 優先度 |
|---|---|---|
| `ActorHistorySync` | フォロー時の過去ログ取得（Bsky 300件、AP 30件） | 低 |
| `ApDelivery{actor_id, kind}` | AP 配送。`kind` は `PostToFollowers`/`DirectMessage`/`Announce`/`UndoAnnounce`/`DeleteNote`/`Reaction`/`UndoReaction`/`UpdateActor`/`DeleteActor`/`FollowResponse`（受信 Follow への Accept/Reject。他の配送より長く、合計おおむね3日リトライする） | 高 |
| `InboundActivityProcess` | 受信アクティビティの解析・保存（inbox は署名検証だけして 202 を返す） | 中 |
| `ActorMetadataResolve` | 相互申告マージの相手を取りに行く（`docs/protocols.md` 11節） | 低 |
| `AtpRepositoryPublish` | 使われていない（enqueue する箇所が無い） | — |
| `BskyVideoPoll{media_file_id}` | Bsky 動画パイプラインの完了待ち | — |
| `BskyPostCommitDeferred{actor_id, post_id, pending_media_file_id}` | 動画・画像付き投稿の ATP コミットを、動画の準備完了または画像の変換版の完成まで遅らせる | — |
| `BskyImageVariant{media_file_id, kind}` | Bsky の blob 上限を超える保存画像から、Bsky に載せる分の lossy WebP を作る。アバター・バナーは完了後にプロフィールを再コミットする | — |
| `ProxyFollowSync` | list-relay 仮想アクターの代理フォロー同期 | — |
| `AccountWithdrawUnfollowAll{actor_id, username}` | 退会時の一括アンフォロー | — |
| `BskyDmSend` / `BskyDmReactionAdd` / `BskyDmReactionRemove` / `BskyDmHide` | Bsky DM の送信・リアクション・「隠す」（`docs/protocols.md` 9節） | 高 |
| `RemoteFollowListSync{actor_id, direction}` | リモートの followers/following 全件取得（同期取得に失敗したときのフォールバック） | 低 |
| `RemoteActorResolve{uri}` | 未登録の actor URI を解決して upsert（フォロー関係は作らない） | 低 |
| `DmRecipientResolve{post_id, uri}` | Fedi 受信 DM の `to` にいるリモートアクターを `post_recipients` に加える | 低 |
| `RemoteInstanceInfoResolve{domain}` | リモートインスタンスの nodeinfo を `remote_instance_meta` にキャッシュ | 低 |
| `RemoteProfileRefresh{actor_id}` | リモートアクターのアバター・バナー・表示名等の再取得（表示時再検証） | 低 |
| `AlsoKnownAsVerify` / `RemoteAlsoKnownAsSync` | 「別のアカウント」の相互検証・同期（表示時再検証） | 低 |
| `BridgeUserLinkResolve{actor_id}` | ブリッジユーザーの実ユーザーへのリンク解決（解決済みなら何もしない） | 低 |
| `BskyListMembershipResolve{list_uri}` | リモート Bsky リストのメンバーを24時間キャッシュ（threadgate `#listRule`） | 低 |
| `BskyGatesFetch{post_id, author_did, at_uri}` | 検索結果として取り込んだ Bsky 投稿の threadgate・postgate を後から取得（`docs/protocols.md`「返信許可・引用可否」） | 中 |
| `BskyPostEditApply{at_uri, cid}` | Bsky 投稿の編集のうち AppView が採用した版を反映（`docs/protocols.md`「投稿の編集の受信」） | 中 |
| `SeiranPostEditFetch{at_uri}` | 他 seiran の投稿の編集を元サーバーの Note から反映（約3日リトライ。`docs/protocols.md`「投稿の編集の受信」） | 中 |
| `FetchBridgeOriginal{bridge_post_id, target_uri, protocol}` | ブリッジポストの元ポストを取りに行く | 中 |
| `FollowImportProcess{request_id}` | フォローインポート（自己再 enqueue 型） | 低 |
| `EmojiImportProcess{request_id}` | 絵文字インポート（Misskey 形式 ZIP、自己再 enqueue 型。7節） | 低 |
| `MigrationFetchRepo` / `MigrationRequestPlcSignature` | DID 転入: リポジトリ取得・ステージング、確認コード送付の要求 | 中 |
| `MigrationImportProcess` / `MigrationImportFollows` | DID 転入: ステージング済みデータの実体化、フォロー関係の反映（自己再 enqueue 型） | 低 |
| `MigrationDeactivateSource` | DID 転入: 移行元アカウントの無効化（ベストエフォート） | 低 |

**自己再 enqueue 型**: 大量の対象を1件ずつ処理し、進捗を DB に反映しつつキャンセル可能にするパターン。対象を DB テーブル（状態列つき）に置き、ジョブは「未処理を1件処理して自分を再度積む」を繰り返し、対象が尽きるかリクエストが `running` でなくなったら止まる。レート制限等で一時的に進めないときは、エラーで WorkerEngine のバックオフに任せず、`enqueue_retry` で一定時間後に自分を積み直す（バックオフは DB 接続エラー等の本当の失敗用。`FollowImportProcess` は5分間隔）。
- `FollowImportProcess`: `follow_import_items` の `pending` を処理する。各行はカンマ区切りの1列目を識別子として読む（Misskey のフォローエクスポート `id,withReplies` 対応）。新規フォロー上限（24時間あたり）は通常のフォローと合算で数えるが、インポートは上限の1割（切り捨て）を残したところで止まって待つ（`FollowLimitUse::Import`）。上限を超える件数をインポートしても、その間ずっと手動のフォローが上限に当たって弾かれる状態にしないため。
- `EmojiImportProcess`: `preparing` なら ZIP の meta.json を `emoji_import_items` に展開して `running` に進め、`running` なら `pending` を15秒ぶん取り込んでから積み直す（1件ずつ積み直すと、取り込みのたびに ZIP の目次を読み直すことになるため）。1件ごとの失敗（画像が壊れている等）は行の結果として記録して先へ進み、ジョブのエラーにはしない。
- `MigrationImportProcess`: `importing_data` ではリポジトリを取り直してから未取り込みのレコードを（`self` を先に）実体化し、尽きて取り直しも済んだら `importing_blobs` に進めて `MigrationImportFollows` を積む。`importing_blobs` では blob を取得・保存する。転入元から取れないもの（取り直し・blob）は後回しにし、それしか残っていなければ `enqueue_retry` でその時刻に積み直す（期限は無い）。取り終えるか利用者が打ち切ったら `deactivating_source` に進めて `MigrationDeactivateSource` を積む（`docs/account_migration.md` 3節）。
- `MigrationImportFollows`: `status` を見ず、未反映の `app.bsky.graph.follow` 行の有無だけで続けるか決める（転入完了を待たない結果整合処理。レート制限も適用しない）。

フォロー作成の実処理は `follow_exec::execute_follow`（`AppState` 非依存）で、API ハンドラ（`AppState::follow_exec_config()`）とジョブ（`JobContext::follow_exec`）が共有する。ターゲット文字列の種別判定は `follow_target::classify_follow_target`。既にフォロー済みでも成功を返し、`FollowOutcome.already_following` で区別する（インポートの進捗表示が「成功」と「既存」を分けて数える）。

**起動時リカバリ**: InMemory キューのリトライ待ちはプロセスの再起動で消えるので、DB に「未完了」の状態を持つジョブは、`spawn_startup_tasks` が起動のたびに無条件で積み直す。

| ジョブ | 未完了の条件 | 関数 |
|---|---|---|
| `FollowImportProcess` | `follow_import_requests.status='running'` | `resume_running_follow_imports` |
| `EmojiImportProcess` | `emoji_import_requests.status IN ('preparing','running')` | `resume_running_emoji_imports` |
| `AccountWithdrawUnfollowAll` | `actors.withdrawn_at IS NOT NULL` かつ `follows` に残存行 | `resume_account_withdraw_unfollow_all` |
| `BskyVideoPoll` | `media_files.bsky_video_status = 'pending'` | `resume_bsky_video_poll` |
| `BskyPostCommitDeferred` | `posts.pending_bsky_media_file_id IS NOT NULL AND at_uri IS NULL` | `resume_bsky_post_commit_deferred` |
| `BskyImageVariant` | `media_bsky_variants.status = 'pending'`（あわせて、変換版を持たない 1MB 超のローカル actor のアバター・バナーを変換待ちに登録する） | `resume_bsky_image_variants` |
| DID 転入の各ジョブ | `at_migration_requests.status` ごとに振り分け | `resume_running_migrations` |
| `MigrationImportFollows` | 未反映の follow 行がある `request_id` | 同上（`list_request_ids_with_pending_follow_materialization`） |

「最後の進捗から一定時間経ったものだけ」等に絞ると、見積もり次第で本当に止まった処理を拾い損ねるので絞らない。

**重複実行の排除（`advisory_lock`）**: 無条件の積み直しは、動いている処理と重複しうる（split-role の複数レプリカや Redis に残ったジョブでも同様）。上記のジョブは開始時に `advisory_lock::try_acquire(pool, key)`（`pg_try_advisory_lock`）を試み、取れなければ何もせず終わる（積み直しもしない。動いている方が続ける）。
- キーは `request_id`・`actor_id`・`media_file_id`・`post_id`。採番元が違うキー同士は 64bit で偶然衝突する確率を無視している。ただし転入の `MigrationImportProcess` と `MigrationImportFollows` は同じ `request_id` で同時に積まれ必ず衝突するので、後者は `-request_id` を使う。
- advisory lock はセッションスコープなので、`try_acquire` は確保した1本の接続を返し、呼び出し側はそれを `release` に渡す。
- 次のジョブを積むジョブは、必ず unlock の後に積む。先に積むと、別ワーカーがすぐ取り出してロック取得に失敗し、積み直さずにチェーンが途切れる。
- 排他は同じリクエスト内の重複だけを防ぐ。インポート中の手動フォローとのレート制限の TOCTOU は実害が小さいので対象外。

**`BskyPostCommitDeferred` のペイロード**: `actor_id`/`post_id`/`pending_media_file_id` だけを持ち、本文・作成時刻・返信先はハンドラが `posts` から読み直す（起動時リカバリで `post_id` だけから再現できるように）。返信先の root/parent は `reply_to_post_id` の投稿の `at_uri`/`at_cid` を両方に使う（`resolve_reply_context` と同じ規約）。`pending_media_file_id` は投稿作成時に `posts.pending_bsky_media_file_id` に保存し、コミット成功後に NULL に戻す。

**表示時再検証**: 外部の状態に依存する値は、表示のたびに外部を取得すると遅く相手にも負荷がかかり、一度きりでは変化に追随できない。そこで表示は DB のキャッシュ値を即座に返し、表示のたびに低優先度の再検証ジョブを積んでキャッシュを更新する（リロードする頃には新しくなっている）。
- 1回で他のジョブを大量に積む重いジョブ（`RemoteFollowListSync` → 多数の `RemoteActorResolve`）を表示のたびに積むと、同じ優先度の他のジョブが進まなくなる。積む場所が1つなら、その層にプロセス内のクールダウン（`DashMap`）を置く（`AppState::remote_follow_sync_recent`、10分）。
- 積む場所が API 層とワーカー層にまたがるなら、ジョブモジュール自体にプロセス内 `static` のクールダウンを置き、両方がそれを経由する（`remote_actor_resolve::should_enqueue`、1時間）。解決できない URI はDBに入らないので、これがネガティブキャッシュも兼ねる。

**並列・排他制御**: ジョブ全体の同時実行数（`Semaphore`、既定32）、ドメイン単位の同時接続数（最大2、リモートから取得するジョブ用。`JobContext::get_domain_semaphore`）、指数バックオフ＋ジッターのリトライ。ATP コミットの直列化はジョブ側ではなく `AtpCommitService` のトランザクションで行う（`docs/protocols.md` 6節）。AP 配送の inbox ファンアウトは `fan_out_activity` が `buffer_unordered` で最大8並列（追加の `tokio::spawn` はしない）。

## 6. 検索セッション管理

HTTP はステートレスで、フロントが検索画面を閉じたことをバックエンドは知れない。そこでメモリ上に「10分の砂時計」としてセッションを持つ。

```rust
pub struct SearchSession {
    pub query: String,
    pub appview_cursor: Option<String>,          // AppViewの次回カーソル
    pub unreturned_appview_posts: Vec<Post>,      // 取得済み未返却バッファ
    pub last_accessed_at: DateTime<Utc>,          // 寿命延長の主軸
    pub appview_exhausted: bool,
}
```

- 寿命はアクセスのたびに延びる10分。
- `SessionStore` trait。実装は `InMemorySessionStore`（`dashmap`）のみ（Redis 版は未実装、`docs/roadmap.md`）。無停止更新で古いプロセスを止めると、そこにあった検索セッションは消え、続きの取得は新しい検索としてやり直しになる。

**ブレンド**（ID ベースの Misskey 互換要求と AppView のカーソルを翻訳する）:
1. **初回**: ローカルDB と AppView（`searchPosts`）を `tokio::join!` で30件ずつ取得し、AppView 分をDBに入れて統一IDを付けてから ID 降順でマージして上位30件を返す。残りはセッションのバッファへ。
2. **過去掘り**（`untilId`）: バッファが `limit` 未満なら AppView から追加取得し、ローカルからも取得して再ブレンドする。
3. **未来掘り**（`sinceId`）: ローカルDBだけ（通過した AppView 投稿は保存済みなので取りこぼさない）。
4. **セッション消滅時**: エラーにせず通常のローカル検索に落とす。

**条件**（検索式とは別のパラメータ。`PostSearchFilters`）: 日時（以降・より前）、投稿者1人、サーバー1つ（ローカル・ほかの Fedi サーバー1つ・Fedi 全体・Bluesky 全体）、ハッシュタグ1つを AND で絞る。検索式が空でも条件があれば検索する。どれも1つずつなのは、Misskey 互換 `notes/search`（`userId`・`host`）・Mastodon 互換 `v2/search`（`account_id`）・AppView の `searchPosts`（`author`・`tag`）がどれも1つずつしか指定できないため（AppView の検索式の中の `from:` の OR は、他の語と組み合わせると効かない）。ローカルは SQL の条件（ハッシュタグは `post_hashtags`）、AppView には `since`・`until`・`author`・`tag` として渡し、その結果をそのまま使う（取り込み済みの投稿にはハッシュタグを記録していないものがあり、DB 側で確かめ直すと落ちる。AppView のタグの照合は本文に出ない `tags` まで見る）。サーバーだけは AppView が絞れない（ローカル・リモート seiran のユーザーの Bluesky 側の投稿も返る）ので、取り込んだ後に確かめる。サーバーに Bluesky 以外を指定したとき、投稿者がローカルユーザーか Bluesky のアカウントを持たないときは AppView に問い合わせない。投稿者はハンドル文字列（`user`。`@user@host`・ローカルのユーザー名・アクター URL・`did:`・Bluesky ハンドル）で受け取りサーバーが解決する（`resolve_author`）。ローカル DB のアクターなら `actor_id` で絞り、DB にいない Bluesky ユーザー（ハンドルは AppView の `getProfile` で DID にする）は DB の投稿を一致なし（`author_not_in_db`）にして DID を AppView の `author` に渡す。どこにも解決できない指定は DB にも AppView にも問い合わせず、結果は空でエラーにしない（Fedi のユーザーは取り込み済みの投稿しか検索できない）。`user_id`（アクター ID）も従来どおり受け付け、`user` があれば `user` を使う。検索式が空なら AppView には `*` を渡す（`q` が必須）。

**AppView の結果の取り込み**（`persist_appview_posts`）: 投稿者を DID ごとに1度だけ並列に解決してから投稿を保存する。初見の投稿者でも宣言レコードは取りに行かない（取得は1人あたり約1秒かかり、検索結果の投稿者は大半が初見のため）。投稿の `seiranPost.counterpartAuthorId` があればそれを申告に使い、無ければジョブで後から取る（`DeclarationLookup::Known`/`Deferred`、`docs/protocols.md` 11節）。

**検索式**（`repository::post_search`）: 検索語を AST にし、同じ AST からローカルの SQL と AppView の検索式を作る。空白/`+` は AND、`|` は OR、先頭 `-` は NOT、二重引用符で語句、括弧でグループ（括弧の不足は入力端で補う）。`from:`・`since:` 等の指定子の形や `OR` という語もただの語として扱う（条件は条件欄で指定するので、検索語の中の指定子が条件とかち合わないように。AppView も `OR` という語は OR として扱わない）。AppView へは語を必ず二重引用符で囲んで組み直す（`to_appview_query`。囲まないと `from:` 等が AppView の指定子として効く。括弧で囲むだけでは指定子の形の語が捨てられ、バックスラッシュでの打ち消しは効かない）。入れ子の AND・OR は必ず括弧で囲む。何も一致しえない式なら AppView に問い合わせない。AppView は曖昧一致（語形の揺れや本文以外の照合）もするので、結果は検索語と厳密には一致しない。SQL は AST からプレースホルダー付きで生成し、LIKE のメタ文字をエスケープする。

マージ・降順ソート・重複排除・返却分とバッファへの分割は `search.rs::merge_sort_dedup_and_split()`（純粋関数）で、`InMemorySearchStore` とともに単体テストがある。

## 7. ストレージ・シークレット管理

**secrets.toml**（`seiran-common::secrets`）: `SEIRAN_CONFIG_DIR`（既定 `./config`）の `secrets.toml` を読み、無ければ生成して 0600 で保存する。中身は `jwt_secret`（256bit hex）、AT Protocol 用 P-256 鍵ペア、AP HTTP Signatures 用 RSA-2048 鍵ペア、`encryption_key`（AES-256-GCM）。`storage_providers.secret_key` 等は `encryption_key` で暗号化して保存する（`crypto.rs`）。

**S3 互換ストレージ**: `storage/selector.rs::select_provider()` が有効なプロバイダーを id 順に見て `capacity_mb` に収まる最初の1件を選ぶ。`storage/s3.rs` が PUT/GET/DELETE（GET は公開URLではなく S3 API で読む。公開URLが CDN 越しで届かない構成でも読めるように）、`media_probe.rs` が動画・音声のプローブ。

**動画の faststart 化**: `video/mp4`/`video/quicktime` は保存直前に `media_probe.rs::faststart_video()`（`ffmpeg -c copy -movflags +faststart`、再エンコードなし）を通す。`moov` アトムがファイル末尾にある mp4 は、ブラウザが `moov` を読むまで再生を始められない（Safari/iOS はほぼ再生不能）。sha256 の重複判定・ffprobe・Bsky 動画パイプラインへの提出は faststart 化前のバイト列で行う。失敗したら元のバイト列を保存する。

**画像アップロード**（`storage/image.rs::prepare_image()`）: 不要に劣化させないため候補を2つ作る。(1) `storage/exif.rs`（`img-parts`）で JPEG/PNG の Exif を Orientation だけに絞った無劣化の候補（画素は再エンコードしない）、(2) Orientation を画素に適用し `MediaKind` ごとの最大サイズにリサイズして WebP ロスレスにした候補。`seiran-common::storage::media_store`（`MediaStore::store_image()`）が両方の sha256+blurhash で重複を確認し、未登録なら小さい方を保存する。保存画像は Bsky の blob 上限に合わせて変えない（AP・画面には元の画質を出す）。Bsky の blob は 1 つの大きさに上限があり（投稿画像 2MB、アバター・バナー 1MB。`MediaKind::bsky_blob_max_bytes`）、超えるレコードは bsky.app のフロントエンドが検証に失敗してフィードから落とすので、保存画像が上限を超えるときは Bsky に載せる分だけの lossy WebP（変換版）を `media_bsky_variants` に別に作る。アップロードのレスポンスは変換を待たず、`Job::BskyImageVariant` が非同期に作る（`storage::make_bsky_variant`）。lossy は長辺 2048px 以内（アバター 600px・バナー 2048×768）で、品質 1〜100 を最大5回のエンコードで二分探索して上限内に収まる最大の品質を採り、1つも収まらなければ縦横を半分にして探索し直す。エンコードは CPU を使うので `spawn_blocking` で行う。変換版は保存画像・ドライブ一覧・重複排除・孤児 GC・容量集計に影響させないため別テーブルにあり、`getBlob` は `media_files` に無い CID をここから引く。アニメーション画像は対象外。API とジョブ（絵文字インポート）が共有し、API 側の `handlers::media_store` はエラーを API のエラーに変換するだけ。img-parts 非対応（静止画 WebP・AVIF・単一フレーム GIF 等）は (2) だけ。アニメーション画像（GIF/APNG/WebP）は元のバイト列を保存する。

**リモートメディアプロキシ（`GET /proxy?url=...`）**: フロントは別オリジンのアバター・添付・サムネイル・絵文字について、直リンクとこのプロキシ経由URLの両方を候補にして順に試す（`mediaSources`。SNS由来は直リンク優先、OGPサムネイルはプロキシ優先）。同一オリジンと、`/api/meta` の `internalMediaOrigins`（有効なストレージの公開URL。R2 等は別サブドメインのことが多い）は直接参照する（25MiB の上限にかからないように）。
- HTTP(S) のみ、資格情報・fragment を拒否、DNS 解決した全IPについて非公開IPを拒否。リダイレクト先も毎回検証し、5回・25MiB・20秒まで。画像・動画・音声以外は中継しない。
- 上流の `Content-Type` が許可リストに無い（`application/octet-stream` 等）ときは、アップロードと同じマジックバイト判定（`sniff_mime_type`）で判定し直し、それでも外れれば拒否する。
- `site_settings.media_proxy_url` があれば、Misskey の `instance.mediaProxy` と同じく `/proxy` まで含む完全なエンドポイントとして `{mediaProxyUrl}?url=...` で使う。
- 検証・取得は `handlers/media_proxy.rs::fetch_validated()` で、`/proxy` とリモート絵文字インポートが共有する。

**リモート絵文字カタログ（#73）**: AP 受信（本文・表示名・リアクション）で見つけたカスタム絵文字を `remote_emojis` に `upsert_seen` する（画像は取り込まない）。管理画面「絵文字」の「リモート」タブと、NoteCard の本文・リアクションの右クリックメニュー（管理者のみ、`EmojiContextMenu.tsx`）から、`EmojiImportDialog.tsx` → `POST /api/admin/emojis/remote/import` で `custom_emojis` に取り込む（`fetch_validated` → `prepare_image` → `store_image`）。

**共有作業ディレクトリ**（`seiran-common::work_dir`、`SEIRAN_WORK_DIR`、既定 `./work`）: API が受け取ったファイルを、別プロセスのワーカーが後から読む置き場所（いまは絵文字インポートの ZIP だけ）。役割を分けた構成ではすべてのバックエンドプロセスで同じディレクトリを共有することを運用の前提にする（Docker では `work-data` ボリューム。blue-green の切り替えをまたいで処理が続くので新旧の色でも共有する）。ジョブが ZIP を見つけられなければ、インポートを `failed`（`zip_missing`）にする。

**絵文字インポート・エクスポート（Misskey 形式 ZIP）**: 形式は Misskey のエクスポートと同じで、ルートに `meta.json`（`metaVersion: 2`、`emojis[].fileName`・`downloaded`・`emoji.{name, category, aliases, license, ...}`）と画像を置く。seiran のタグは `aliases` に対応する。
- インポート（`handlers/admin/emoji_import.rs`）: `POST /api/admin/emojis/import` が ZIP（上限 500MB。前段の nginx・LB もこのパスだけ同じ上限にし、他のパスは 100MB のまま）をメモリに溜めずに作業ディレクトリへ書き出し、`preparing` のリクエストを作って `EmojiImportProcess` を積む（5節）。進捗は DB の集計で返すので（`GET /api/admin/emojis/import`）、どのプロセスに問い合わせても、再起動をまたいでも見える。実行中はサイト全体で1本だけ（`EMOJI_IMPORT_RUNNING`）。中止（`POST /api/admin/emojis/import/cancel`）は状態を変えるだけで、ZIP は次に動くジョブが消す（取り込み中のジョブが読んでいるファイルを API が消さないため）。完了・中止・失敗のどれでも最後にジョブが ZIP を消す。既にあるショートコードは上書きせずスキップする。ショートコードの文字種は手動登録と同じ（`is_valid_emoji_shortcode`）。
- エクスポート（`handlers/admin/emoji_export.rs`）: ZIP をサーバーでもブラウザでも溜めずに、作りながら送る。認証は localStorage の Bearer トークンなので、ブラウザ標準のダウンロード（ディスクへ直接書く）には載せられない。そこで `POST /api/admin/emojis/export/ticket` が用途を限った60秒のトークン（`LocalAuthProvider::generate_purpose_token`、用途 `emoji_export`）付きの URL を返し、フロントはそれを開く。`GET /api/admin/emojis/export?ticket=...` は使う時点でもロールと退会を確かめる。画像はストレージから S3 API で読み、圧縮済みなので無圧縮（Stored）で格納する（`meta.json` だけ deflate）。ZIP の書き込みは同期 API なので `spawn_blocking` のスレッドで行い、画像の取得（非同期）とはチャネルでつなぐ。読めなかった画像は `downloaded: false` で載せる（インポート側は Misskey と同じく飛ばす。seiran のインポートでは ZIP に無いファイルとして `file_missing` になる）。

**未設定アバター（#211）**: アバターの無いローカル actor には、`actor_id` をシードに色相・目・口を決めた顔を `GET /api/avatars/:actor_id` で返す（生成と URL は `seiran-common::avatar`）。形式は SVG 非対応の Misskey クライアントのため PNG。内容は ID で決まるので `immutable` で長期キャッシュし、生成仕様を変えたら URL の `v` を上げる（現在 `v=5`）。フロント用 API・Misskey 互換 API とも同じ URL を返す。`/api` 配下に置くのは Cloudflare Tunnel の既存ルーティングを使うため。顔は目の間隔3段階（18/23/28）、口は原型の80%、笑顔の一種は上辺が直線のD型。ATP 側の扱いは `docs/protocols.md` 7節「代替アバターの ATP blob」。

**PWA**: `GET /manifest.webmanifest` が `site_settings`（`site_name`/`site_color`/`site_icon_sha256`）から Web App Manifest を毎回生成する（`display: standalone`）。アイコンは `GET /api/site-icon/:sha256/:size` がサイトアイコンを指定サイズの PNG にして返す。URL が sha256 を含むので `immutable` で長期キャッシュできる。アニメーション画像はリサイズせずそのまま返す（`image` crate がアニメーション PNG/WebP を書き出せず、演出を静止画にしないため）。`/favicon.ico` は `site_icon_sha256` があれば `/api/site-icon/:sha256/32`、無ければ `site_icon_url` へリダイレクトする。`GET /api/apple-touch-icon.png` は iOS/iPadOS のホーム画面用で、iOS がマニフェストの `icons` を当てにできず `<link rel="apple-touch-icon">` を使うため index.html から指す。透過部分は黒で塗られるので、180px のアイコンを `site_color` と白を等分に混ぜた不透明な背景に重ねて返す（設定変更に追従するため `max-age=300`）。nginx は `/favicon.ico` と `/manifest.webmanifest` を API ロールへ振る。Service Worker は無い（オフライン動作・プッシュ通知は非対応）。

## 8. フロントエンド

React 19 + Vite + TypeScript。react-router-dom v7 を declarative mode（`<BrowserRouter>` とフック）で使い、データルーターは使わない。`frontend/src/`:

- `api/` — API クライアント。`core.ts`（`request`/`uploadFormData`/`ApiError`/`getErrorMessage()`）、`types.ts`（型と `Note` の正規化）、`webauthn.ts`、領域別モジュール（`auth`/`notes`/`users`/`admin`/`follows`/`lists`/`misc`）。`client.ts` はそれらを `api` に集約するだけ。フォロー操作は actor 行を持つ画面では `actorId` で呼ぶ（`follows.ts` の `followTargetOf`）。
- `components/layout/` — `AppShell`（3ペインの外枠）、`LeftNav`
- `components/note/` — `NoteCard`（タイムライン・詳細・プロフィール共通）、`PostComposer`、`ReactionChips`（チップのホバーでリアクター一覧をポップオーバー）、`ReactionPicker`、`HlsVideo`、`RichText` 等
  - `ReactionPicker` は `Modal` 内の `EmojiPickerPanel`。Unicode 絵文字データ（`unicode-emoji-json`）は `React.lazy` で遅延ロードする。カスタム絵文字は数千件になりうるので、`EmojiImage` は `hooks/useLazyVisible.ts`（root ごとに共有する `IntersectionObserver`）で視界外の `img` を描かず、グリッドは `PagedGrid` が200件ずつ段階的に描く。
  - 絵文字の検索索引（`lib/emojiAnnotations.ts`）は `emojibase-data` の生 JSON（1言語700〜800kB）を使わず、postinstall で `scripts/build-emoji-annotations.mjs` が生成する軽量 JSON（`src/generated/emoji-annotations/`、git 管理外、1言語170〜220kB）を言語ごとに動的 import する。
  - `RichText` は Markdown リンク・生URL・`@mention`・`#ハッシュタグ`・絵文字ショートコードを1パスでリンク等に変換する（`[#foo](リモートURL)` も `/tags/foo` に読み替える）。`EmojiText` はショートコード置換だけで、アンケート選択肢の表示にも使う。マップのキーは `:name:` 形式・コロンなし（Misskey 互換 API の `user.emojis`）のどちらでも引ける。
  - ユーザーの表示名は必ず `components/common/DisplayName`（表示名が空ならフォールバック文字列、`EmojiText` で展開）で描く。表示名を返す API（タイムライン・プロフィール・フォロー一覧・フォローリクエスト・ミュート/ブロック・リストメンバー・アクター検索/サジェスト・DM 相手・リポスト一覧・凍結アクター・別のアカウント等）はどれも `actors.emoji_map` を `emojis` として添える（変換は `seiran_common::emoji_map::to_string_map`）。添え忘れるとその画面だけショートコードが文字のまま出る。`title` 属性やアバターの頭文字のように画像を置けない所だけは素の文字列を使う。選択肢中のショートコードは、ローカル投稿作成・AP 受信とも本文と同じ経路（`with_poll_option_names` で本文に連結して解決）で `emoji_map` に入る。
  - 引用（`quote`）は1段だけ埋め込まれ、本文直下の枠付きカードで描く。カードは返信マーカー・ユーザー・CW・本文・時刻・添付・アンケート・リアクションを再利用し、引用元自身の引用は「引用あり」とだけ出す。
- `components/right/` — 右ペインのタブ内容（`NotificationsPanel`、`SearchPanel`、`FollowListPanel`、ポスト詳細の `AuthorPanel`・`ReplyThreadPanel`（`GET /api/notes/:id/replies` のフラット配列を `replyId`/`quoteId` でツリーにする）・`ReactionListPanel`・`RepostListPanel`（取り消し済みも含む）。`docs/ui_spec.md` 2.3節）
- `components/admin/` — 管理画面
- `components/dm/` — `RecipientPicker`（DM 宛先の chip 入力。Bsky と他プロトコルの混在を警告）
- アクター検索は用途別: `GET /api/actors/search` はリスト編集・DM 向けの表示名/全ハンドル部分一致、`GET /api/actors/suggest` は `ComposerEditor` 向けのハンドル前方一致で、応答の `target`（入力形式に応じたローカル短縮/Fedi/Bsky 表記）をそのまま挿入する。いずれも既知のアクターだけを探し、リモート取得はしない。
- `contexts/`
  - `AuthContext`: 起動時のセッション確認は `authSession.ts::resolveSession()`。`GET /api/auth/me` が明示的な 401 のときだけトークンを捨ててログアウトし、それ以外（再起動中の接続断・5xx）は 1s/2s/4s でリトライしても駄目ならトークンを保ったまま `sessionUnresolved` にする（バックエンドの再起動でログインが失われないように）。その間 `RequireAuth` はログイン画面へ誘導せず、`ServerUnavailableDialog` が5秒間隔で再試行して復旧したら閉じる。任意の API の 401 でも即ログアウトせず、同じ方針で `/auth/me` を1本にまとめて再確認する。
  - `ComposerContext`: 返信モーダルと、`openCompose(initialText)` による本文プリフィル付き投稿モーダル。
  - `RightPaneContext`: 右ペインのサブタブ状態と、ポスト詳細「前後のポスト」のスクロール位置（ポストIDごと）。
  - `StreamingContext`: WebSocket の集約。接続（`useStreaming`）はページが非表示（`visibilitychange` で `hidden`）の間は切り、表示されたらつなぎ直す（見ていない画面への配信の帯域を省くため）。接続していない間があった後の接続確立では、通知一覧・通知の未読数・DM・承認待ちフォロー・予約の件数を REST で取り直す（その間の新着シグナルは届いていないため）。タイムライン新着はチャンネル購読（`subscribeChannel(spec, onNote)`）で受け、閲覧者権限付きの `GET /api/notes/:id` で完全な `NoteResponse` に補完してから渡す（`resolveStreamNote`。失敗時はストリームのペイロードを使う）。購読中のチャンネルは再接続時（`onOpen`）に全部 `connect` し直す。`HomePage` は表示タブが変わるたびに購読を切り替える。DM 新着は `registerDirectMessage` で振り分け、未読数 `dmUnreadCount` を LeftNav のバッジに渡す。通知の未読数 `unread` も同様に LeftNav とスマホ下部の🔔のバッジに渡す（通知一覧の表示中は `registerNotifViewer` で0に保つ）。`followAccepted` で `followStatusStore` を更新する。
  - `ToastContext`: トースト通知。
- `stores/` — モジュールスコープの `Map` + `useSyncExternalStore` の外部ストア。同じ対象が画面内の複数コンポーネントに同時に出るので、ローカル state で持たずここを購読する。
  - `followStatusStore.ts`（`userRelationshipStore` のファサード）: フォロー状態。キーは `lib/format.ts` の `profileQuery(username, domain)`。
  - `reactionStore.ts`: リアクション集計（キーはノートID）。WS のリアルタイム更新もここに書くので、`HomeFeedContext`（ブラウザバック時にタイムラインを再取得せず復元するための Note 配列キャッシュ）の集計が古くても表示は最新になる。
  - `pollVoteStore.ts`: アンケート票数（`pollUpdated`）。
- `pages/` — 画面単位のコンポーネント
- `i18n/` — `react-i18next` + `i18next-browser-languagedetector`。
  - 表示言語（`displayLanguages`、8言語: `en`/`ja`/`zh-Hant`/`zh-Hans`/`ko`/`es`/`de`/`fr`）とポスト言語（`postLanguages`、7言語。中国語は `zh` のみで `SUPPORTED_LANGUAGES` と一致）を別に持つ。`postLanguageBase()` が表示言語をポスト言語に丸める（投稿フォームの既定値・絵文字アノテーションの言語）。
  - 「自動」はブラウザ設定から判定し、`normalizeDetectedLanguage()` が `zh-TW`/`zh-HK`/`zh-MO` → `zh-Hant`、他の `zh` → `zh-Hans`、他言語は言語部分に正規化する（対応外は `en`）。`detection.convertDetectedLanguage` と `load: "currentOnly"`（`languageOnly` だと `zh-Hant` が `zh` に丸められる）にも使う。
  - 設定画面で明示的に選ぶと `localStorage` に記憶し、ログイン中は `users.language_preference` を優先する（`AuthContext` が適用）。
- タイムゾーン: 画面の中の日付（投稿検索の日付条件など）はブラウザのタイムゾーンで解釈し、API には RFC 3339 の時刻で送る。タイムゾーンを送らないクライアント（Mastodon 互換 API）のために、`AuthContext.login()`（ログイン・登録・初期セットアップ・DID 転入完了の共通の入口）がブラウザのタイムゾーンを `users.time_zone` に記録する（`docs/database.md`）。
  - 翻訳は `i18n/locales/{言語}/{名前空間}.json` に分け、`import.meta.glob` でバンドルする。`i18n/index.test.ts` が全言語のキーと補間変数の一致を検査する。名前空間分割は、ユーザー製の言語ファイルを `i18n.addResourceBundle()` で追加する構想を見据えたもの。

3ペインのレイアウト仕様は `docs/ui_spec.md`。

**ローカル開発サーバーの標準運用**: agentic coding が主体なので、HMR 付きの dev サーバー（`npm run dev`、5173。StrictMode の effect 二重実行など開発ビルド固有の挙動がある）ではなく、`npm run build:watch`（変更のたびに本番相当のビルド）を常駐させ、その出力先 `frontend/dist` をバックエンドが `SEIRAN_FRONTEND_DIR` で配る（3000番がフロントエンドも API も受ける）。公開イメージと同じ配信経路・同じキャッシュヘッダーで、常に本番相当のコードを確認できる。`docker-compose.dev.yml` の `frontend-build` がこれを常駐させ、`seiran-dev` が `frontend/dist` を `SEIRAN_FRONTEND_DIR` として配る。人手で UI を細かく調整するときは `npm run dev`（5173）を使ってよく、そのときは `FRONTEND_ORIGIN` を `http://localhost:5173` にする（CORS の許可先。OGP は `SEIRAN_FRONTEND_DIR` があればそちらを読む）。

**開発サーバーの健全性確認**: プロセスが生きていても正しく動いているとは限らない。
- `vite build --watch` は、この環境ではネイティブのファイル監視が信頼できず、変更検知だけが黙って止まることがある。`frontend-build` は `CHOKIDAR_USEPOLLING=true` を付けて起動する。疑わしければ `ls -la frontend/dist/assets/*.js` の更新時刻（ファイル名はコンテンツハッシュ入り）を編集時刻と比べ、古ければ `docker compose -f docker-compose.dev.yml restart frontend-build` する（バックエンドは毎回ディレクトリから読むので再起動不要）。
- バックエンド（`seiran-dev`、3000）も `docker ps` ではなく `curl localhost:3000/` 等の実応答で確認する。
- 「生きているのに動きがおかしい」ときは `df -h` も見る。`target/` は肥大化しやすく、逼迫すると原因不明な壊れ方をする（`cargo clean` で回収できる）。

**開発用プロキシと Vite 内部パス**: `vite.config.ts` の dev サーバーは `/@:handle` をバックエンドへ転送するが、単純なプレフィックス一致だと `/@vite/client`・`/@react-refresh`・`/@fs/...`・`/@id/...` まで転送して白画面になるので、それらを除く正規表現にしている。

## 8.1 OGP (Open Graph) 対応

SPA の index.html には投稿・プロフィールごとの `<meta>` が無い。User-Agent で既知の bot だけを出し分けると未知のクローラーを取りこぼすので、`/notes/:id`・`/@:handle`（AP の `Accept` を除く）は常に、index.html の `<head>` に OGP を注入したものを返す。ブラウザはそのまま SPA が起動し、クローラーは `<meta>` だけを読む。

- それ以外の SPA のページ（トップページ等、`handlers::frontend` が index.html を返すとき）は、サイト全体の OGP を注入する（`ogp::site_ogp_html`）。タイトル・`og:site_name` はサイト名（タグ除去、未設定なら `seiran`）、説明はサイト説明（タグ除去・1行化・140字で切る）、画像はアップロードしたサイトアイコンの 512px 版（`/api/site-icon/{sha256}/512`。`/favicon.ico` の 32px はカードに小さすぎる）、無ければ URL 指定のアイコン。正方形の画像なので `twitter:card` は `summary`（プロフィールのアバターも同じ。`summary_large_image` は投稿の添付画像だけ）。`/` もディレクトリの index.html を自動で返させず注入側へ回す。注入は `SEIRAN_FRONTEND_DIR` でバックエンドがフロントエンドを配る構成だけで効く（別の Web サーバーが index.html を配る構成では素の index.html のまま）。
- 言語: 投稿・プロフィールのタイトルの書式と、サイト説明が未設定のときの既定文は `Accept-Language` の言語で出す（`locales/{言語}/ogp.json`、無ければ `en`。11節「サーバーの文言の言語」）。リンクカードを作るクローラーの多くは `Accept-Language` を送らないので、実際には英語になることが多い。サイト説明・投稿本文は書かれた言語のまま。注入した応答には `Vary: Accept-Language` と `Cache-Control: no-cache` を付ける。

- `handlers/ogp.rs` が DB から投稿/アクターを取り、`SEIRAN_FRONTEND_DIR` の index.html（未設定なら `state.frontend_origin`、既定 `http://frontend:5173`、`FRONTEND_ORIGIN` で変更可、から取得）に `<title>`・OGP・Twitter Card を注入する。`GET /notes/:id` は `get_note_ap` が `Accept` で AP の JSON-LD と出し分け、`GET /@:handle` はプロフィール専用。
- 見つからない・DB エラー時はサイト全体の OGP を注入した index.html を返す（404 を返すと SPA が起動できず、「見つかりません」表示やリモートアクターの取得が動かない）。
- 可視性は通常の閲覧と同じ判定（`find_by_id_for_viewer` を viewer 無しで呼ぶ）。
- nginx と Vite の proxy は `/notes`・`/@`・`/announces` を常にバックエンドへ転送する。
- リポスト（Announce）の AP の URL は `/announces/:id`。ブラウザで開かれたら `get_announce_redirect` が `/notes/:id` へリダイレクトする（AP クライアント向けの Announce 応答は未実装で 404）。
- Docker では `fetch_spa_html` の Host ヘッダーがコンテナ名（`frontend`）になるので、`vite.config.ts` の `server`/`preview` の `allowedHosts` に `LOCAL_DOMAIN` と `"frontend"` の両方を入れる。無いと Vite が内部取得を弾き、`/notes/:id`・`/@:handle` の直接アクセスがすべて壊れる。

## 8.2 `/users/:username`（AP actor ID）の旧形式プロフィールURL互換

`/users/:username` は AP actor の `id` として恒久的に維持する。`/@handle` 形式の導入前はブラウザ向けのプロフィールURLでもあり、リモートに残るプロフィール記録がこれを actor URL として持っている。

- `actor.rs::actor_handler`: `Accept` に `activity+json`/`ld+json` を含まない（ブラウザ）なら `/@:username` へ 302。AP クライアントには Actor JSON-LD（`id`/`publicKey.owner` は `/users/:username` のまま、`url` は `/@:username`）。
- `webfinger.rs`: `resource` が `acct:user@domain` でも `https://{domain}/users/{username}` でも同じ応答を返す（キャッシュ済みの actor URL で再検証してくる実装がある）。
- nginx は `/users/` 配下を常にバックエンドへ転送する。

## 9. テストとCI

**CI**（GitHub Actions）:
- `Changes` job が、検査 job（`Rust`・`Frontend`・`E2E`）ごとに検査対象のファイル群の指紋を取り、同じ指紋で通った記録があればその job を `if` でスキップする（`.github/scripts/ci-changes.sh`）。記録は各 job が最後に残すアーティファクト `ci-pass-<job>-<指紋>`（7日保存）。PR で通った中身が main に入っても検査をやり直さない（PR の実行のキャッシュは main から読めないので、リポジトリ全体から名前で探せるアーティファクトにする）。フォークからの PR はワークフロー自体を書き換えて偽の記録を作れるので、このリポジトリ自身のブランチの実行が残した記録だけを信用する。指紋の対象は、`Rust` が `crates/`・`Cargo.toml`・`Cargo.lock`・`.cargo/`、`Frontend` が `frontend/`、`E2E` がリポジトリ全体から E2E の動作に関係しないと分かっているもの（`docs/`、ルート直下の Markdown、`LICENSE`、検査の定義以外の `.github/`、E2E が使わない運用のためのファイル: ルートの `docker-compose*.yml`、`docker/`（E2E の DB を作る `docker/Dockerfile.postgres` は除かない）、`scripts/`、`.env.example`）を除いたもの。`E2E` はシステム全体を確かめる検査で何を変えたら壊れるかを列挙できない（DB のイメージ、マイグレーション、ビルド設定等）ので、含めるパスでなく除くパスを列挙する。どれも検査の定義（`ci.yml`・`ci-changes.sh`）を含む。版の番号（`Cargo.toml` の `[workspace.package].version`・`version_suffix`、`Cargo.lock` の seiran の crate の版、`frontend/package.json` の `version`・`versionSuffix`、`package-lock.json` の `version`）は空にしてから指紋を取るので、版上げ・接尾辞の変更だけのコミットは直前と同じ指紋になり、直前が通っていれば検査を省く。手動実行では記録を見ずに全部走らせる。`gitleaks` は毎回。ワークフロー単位の `paths` で絞らないのは、必須チェックの job が報告されないと未着扱いでマージ（auto-merge を含む）が止まるため。`if` でスキップした job は skipped を報告し、必須チェックを満たす。`Changes` 自体が失敗すると検査 job がすべてスキップされ必須チェックを満たしてしまうので、`Changes` も必須チェックに入れる。
- `Rust` job: `cargo fmt --all -- --check` と `clippy -- -D warnings`。
- `Frontend` job: 型チェック・lint（警告も失敗）・Vitest。
- `E2E` job（Node.js 26・Chromium・E2E 専用 PostgreSQL）: まず DB 結合テスト（`crates/seiran-api/tests/*_integration.rs`、`#[ignore]` 付き。`cargo test -p seiran-api --tests -- --ignored`）を同じ専用DBで実行し、`docker compose down -v` で DB を捨ててから全 Playwright テストを実行する（E2E は空のDBから始める前提）。結合テストのハーネス（`tests/support/mod.rs`）がマイグレーションとテストユーザー（`seiran1` 等、パスワード `seiranda`）を用意する。失敗時は `playwright-report`/`test-results` を7日間保存する。rust-cache は `Rust` job と `shared-key` で共有（E2E 側は読み取りのみ）、Postgres イメージは Buildx の GHA キャッシュ、Playwright のブラウザは `actions/cache`。
- `dtolnay/rust-toolchain@stable` は両 job とも `toolchain` のバージョンを固定する。固定しないと新しい stable のたびに clippy に lint が増え、コード変更なしに CI が落ちる。更新するときは両 job を揃える。

**E2E**（`e2e/`、`cd e2e && npm test`）: 外部の実サービス（Fedi/Bsky・PLC・Relay）とは通信せず、相手をすべてローカルのスタブに置き換える。ポートは開発サーバーと別（バックエンド3100・フロント5273、`e2e/ports.ts`）なので、開発サーバーを止めなくてよい。

- `playwright.config.ts` の `webServer` がスタブ PLC・スタブ AppView・スタブ Fedi・バックエンド・フロントを起動する。バックエンドには `PLC_DIRECTORY_BASE_URL`/`ATP_APPVIEW_URL` をスタブへ、`ATP_RELAY_URL` を存在しないポートへ、`SEIRAN_ALLOW_PRIVATE_NETWORK=true`（スタブが 127.0.0.1 のため）を渡す。
  - 全 `webServer` の `reuseExistingServer` は `false` 固定（変更禁止）。`true` だとポートが空いていない場合に既存のサーバーへ相乗りし、実開発DBへのテストデータ混入や本物の plc.directory への誤登録を起こす。
  - Playwright は「webServer 起動 → globalSetup」の順なので、E2E 用 Postgres（`e2e/docker-compose.yml`、5433）の起動待ちはバックエンドの `command` の前段（`scripts/wait-for-db.ts`）に入れている。`global-setup.ts` は起動済みのバックエンドで初期管理者を作る（`users` が空だとフロントは常にセットアップ画面を出すため）。`globalTeardown` が DB を `down -v` で捨てる。
  - project は3つ（`workers` は CI 3・ローカル4）。大半は `main`。`storage_providers` に触れる spec（スタブ S3 の登録が競合する）は `storage-serial`（project 内 `workers: 1`、`main` と並行）、`site_settings` やスタブのグローバル状態に触れる spec は `globals-serial`（`main`・`storage-serial` の後に排他で実行）。
- `fixtures/stub-plc-server.ts`: plc.directory のスタブ（`tsx` で直接実行）。genesis op を保持し、DID 文書にして返す。
- `fixtures/stub-appview-server.ts`: AppView のスタブ。主要エンドポイントに空の結果を返す。
- `fixtures/stub-fedi-server.ts`: リモート AP アクターのスタブ。正規の HTTP Signatures で署名した Follow を送り、フォロー後に配送された投稿・返信・リポストを自分の inbox で記録する。
- `fixtures/api-helpers.ts`: 前提データ（相手ユーザー等）は UI ではなく API で作り、`seedAuth()` で localStorage にトークンを仕込んでログイン操作を省く（`login.spec.ts` だけはフォームを操作する）。
- DB はテスト実行全体で共有するので、各テストは一意なプレフィックス＋タイムスタンプでユーザーを作る。手動検証用の `seiran{n}` とは別DB。
- フロントはブラウザのロケールで言語を決めるので `use.locale` を `ja-JP` に固定している。
- Cloudflare DNS（TXT 自動登録）と、本物の Jetstream が要る Bsky 受信系は対象外。

## 10. 環境変数

| カテゴリ | 変数 |
|---|---|
| ドメイン | 自ホストドメインは `instance_domain` テーブル（一度確定したら不変、`LocalDomain`/`InstanceDomainRepository`）から起動時に読む。未確定なら `LOCAL_DOMAIN` の値で確定させる。どちらも無い新規インストールでは、初回セットアップ（`POST /api/setup`）でリクエストの生の `Host` ヘッダーから確定する（`GET /api/setup/status` が候補 `domain_candidate` を返し、フロントが確認後そのまま送り返し、サーバーは送信時の `Host` と一致するか検証する。不一致は `DOMAIN_MISMATCH`）。セットアップで確定させるのはリクエストを受けたプロセスだけなので、未確定で起動したプロセスは確定するまで5秒ごとに `instance_domain` を読み直して反映する（`watch_until_confirmed`。api・federation・firehose・worker を分けた構成で、他のプロセスが再起動まで `localhost` のまま動かないようにするため）。`Host` が無い・`localhost`・IP 直打ちなら「シングルホストモード」（連合なし、DID を持たないローカルユーザー、`actors.domain='localhost'`） |
| 起動ポート | 既定3000。環境変数 `SEIRAN_PORT`、起動オプション `--port` の順に上書きする（数値として読めなければ起動を止める） |
| データベース | `POSTGRES_USER`/`POSTGRES_PASSWORD`/`POSTGRES_DB`、`DB_HOST`/`DB_PORT`（既定 `localhost`/5432。Docker では `DB_HOST=db`）、`DB_MAX_CONNECTIONS`（未設定ならロールごとに算出、3節）。完成済みの `DATABASE_URL` は使わない（`db::get_db_pool`） |
| プロセス間の共有 | `REDIS_URL`（ジョブキュー・リアルタイム配信・subscribeRepos。複数のプロセスが同時に動く構成で必須。`all` を1つだけ動かすなら不要。3節） |
| クライアントIP | `TRUSTED_PROXIES`（カンマ区切りの CIDR、既定はループバックとプライベートアドレス。4節） |
| 本番・単騎運用 | `SEIRAN_VERSION`（動かす版）、`SEIRAN_IMAGE`（既定 `seiranorg/seiran`）。3.1節 |
| フロントエンドの配信・アクセスログ | `SEIRAN_FRONTEND_DIR`（ビルド済みフロントエンドのディレクトリ。公開イメージでは設定済み）、`SEIRAN_ACCESS_LOG_DIR`（アクセスログの書き出し先。未設定なら書かない）、`SEIRAN_ACCESS_LOG_KEEP_DAYS`（既定14）。3.1節 |
| シークレット | `SEIRAN_CONFIG_DIR`（既定 `./config`）。JWT secret 等は `secrets.toml` で自動生成する |
| 共有作業ディレクトリ | `SEIRAN_WORK_DIR`（既定 `./work`）。API が受け取ったファイル（絵文字インポートの ZIP）をジョブが読む。複数プロセス構成では全バックエンドで共有する。7節 |
| DBバックアップ | `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY`/`AWS_DEFAULT_REGION`/`S3_ENDPOINT`（R2 の API トークン）、`BACKUP_OBJECT_S3URL`（`s3://<bucket>/<prefix>`）。`cron` サービスと `scripts/backup-db.sh` が `.env` から読む |
| 外部サービス | `TUNNEL_TOKEN`（Cloudflare Tunnel。ハンドル検証 TXT 用の Cloudflare DNS トークン/Zone ID は環境変数ではなく管理画面設定 `site_settings`）、`ATP_RELAY_URL`（`requestCrawl` 先、カンマ区切り、既定 `https://bsky.network`）、`PLC_DIRECTORY_BASE_URL`（既定 `https://plc.directory`）、`ATP_APPVIEW_URL`（既定 `https://api.bsky.app`）、`SEIRAN_ALLOW_PRIVATE_NETWORK`（`true` で連合用クライアントの非公開IP拒否を無効化。E2E 専用） |
| 開発・一回限り | `WEBAUTHN_ORIGIN`（ローカル/E2E のパスキー origin）、`ATP_BACKFILL_UNSET_AVATAR_PROFILES_ONCE`、`BSKY_FOLLOWER_POLL_INTERVAL_SECS` |
| SMTP | 環境変数ではなく `site_settings`（管理 API）で設定する。管理 API の `POST /api/admin/site-settings/smtp-test`（接続・認証の確認）と `/smtp-test-email`（テスト送信）は、保存済みの値にリクエストの値を重ねて試す |

## 11. 横断機能の構成メモ

- **「開く」**（`handlers/open_target.rs`）は薄いオーケストレーション層で、Bsky は `seiran-common::atp`、AP Actor は `target_resolve`、AP 投稿は受信 Create ジョブを再利用する。外部の ActivityStreams 文書の取得はメディアプロキシと同じ検証（DNS 固定・非公開IP拒否・リダイレクト再検証）を通す。フロントの `OpenTargetDialog` は QR を同期認識し、重い OCR Worker は読み取り開始後に動的 import する。
- **通報**は `ReportModal` と `POST /api/reports` でローカル・Fedi・Bsky を統一し、管理画面の「通報」タブで台帳閲覧・クローズ・内部コメント・制限/隔離/凍結/投稿削除・リモート転送を行う（転送の仕様は `docs/protocols.md`「通報配送」）。
- **調停者を止めない**: admin・moderator のローカルユーザーは凍結できない（`actors.suspended_at` を更新する `set_suspended` が対象のロールを1文の中で確かめ、`SUBJECT_IS_PRIVILEGED` を返す。通報・ユーザー管理・ユーザー操作メニューのどの経路でも同じ）。通報からの制限・隔離もしない。ロールを変えるのは、ユーザー管理（admin）と、ユーザー操作メニューの `POST /api/admin/actors/:id/role`（admin はすべて、moderator は moderator 未満の相手を moderator 未満のロールの間でだけ。自分自身は変えない）。moderator が admin や他の moderator を止めたり降格・昇格したりできないようにするため。
- **設定の同時編集**（`seiran_common::edit_diff`）: 設定画面・管理画面の保存は、画面を開いた（最後に保存した）時点の値 `from` と保存したい値 `to` の組（`Edit::Change`）を項目ごとに送り、サーバーはトランザクションの中で現在値を読んで（ロックして）差分を当て、当てられなければ何も保存せず `EDIT_CONFLICT`（409）を返す。画面の値を丸ごと送る方式では、同じ設定を別のタブ・端末で開いていると、後から保存した画面が先に保存された変更を古い値で上書きするため。
  - カスタム絵文字のカテゴリの改名（`POST /api/admin/emojis/categories/rename`）は、カテゴリという行が無く各絵文字の属性なので、画面がそのカテゴリに表示していた絵文字の ID も送り、1件ずつ差分として当てる。1件でも別のカテゴリへ移されていれば、また画面の知らない間に改名先と同名のカテゴリができていれば、何も変えず `EDIT_CONFLICT`。画面の知らない間に改名元へ加わった絵文字は一緒に改名する（置いていくと古い名前のカテゴリが残るため）。
  - 値（真偽・数値・選択肢・ID 等）は「現在値が `from` か `to` なら `to`、`from` と `to` が同じなら現在値のまま、それ以外は衝突」。複数行のテキスト（サイトの説明・利用規約・oEmbed 許可ドメイン・自己紹介・絵文字のライセンス・予約投稿の本文と CW）は `from` を共通祖先にした行単位の 3-way マージ（`diffy`）で、重なれば衝突。順序と重複に意味の無い一覧（拒否サーバー・絵文字のタグ）は集合として、`from` から `to` で足した要素を足し除いた要素を除く（衝突しない）。予約投稿の内容（投稿リクエストの JSON）はキーごとに値かテキストとして当てる（`merge_object`）。
  - マージした結果が上限を超えたとき（自己紹介の文字数、予約投稿の検証）も衝突として扱う。編集後の値は上限内と確かめてあるので、超えるのは別の画面の変更と合わせたときだけで、どちらかを削らないと保存できないため。
  - 現在値の読み出しと書き込みは直列化する: 行のある設定は1つのトランザクションで `SELECT ... FOR UPDATE`（プロフィール・リスト・ストレージ・カスタム絵文字）、行の無いキーもある `site_settings` と一覧を丸ごと置き換える `denied_hosts` は `LOCK TABLE ... IN SHARE ROW EXCLUSIVE MODE`（書き込み同士だけを待たせ、読むだけの `SELECT` は待たせない）。1列だけの即時保存（表示言語・投稿の通知の範囲・ロール）は `WHERE` に「現在値が `from` か `to`」を足した1文の `UPDATE` で当てる。予約投稿は検証（返信先の確認等）にリモートへの問い合わせを含み、ロックしたまま待てないので、読んだ時点の `scheduled_posts.revision` のままなら書く1文の `UPDATE` で保存し、その間に書き換えられていたら読み直して当て直す（3回まで）。「今すぐ投稿」も編集画面を開いた時点の内容からの差分を今の予約に当ててから投稿する。
  - 値だけ（`Edit::Set`）も受け付け、現在値にかかわらず上書きする。差分を送らない版の画面（無停止更新の間に開いたままの古いタブ）、書き込み専用の項目（SMTP パスワード等。画面は現在値を知らない）、スイッチの即時保存（押した時点の表示と逆の値にするだけで衝突しようがない）、編集前の値を送らない Mastodon 互換の `update_credentials` が使う。
  - フロントは `lib/editDiff.ts` の `diffEdits(基準, 画面の値)` で変えた項目だけの差分を作り、保存に成功したらレスポンス（別の画面の変更も取り込んだ値）を画面と基準の両方に入れる。プロフィールのアイコン・背景画像の編集前の値として、本人のプロフィール取得にだけ `avatar_media_id`・`banner_media_id` を載せる。
- **Snowflake ID** はブラウザで精度を失わないよう、API では文字列で受け渡す。
- **予約投稿**（`handlers/scheduled_posts.rs`）: 投稿 API の本文（`CreateNoteRequest`）をそのまま `scheduled_posts.request` に保存し、予約日時に通常の投稿処理（`notes::creation::publish_scheduled_post`）へ流す。`posts` に公開前の行は作らない（作ると可視性判定・タイムライン・検索・配送のすべてが「公開前」を扱う必要が生じる）。受け付け時にも同じ検証を予約日時を「今」として通し、投稿数・話しかけた相手のレート制限だけは実行時に数える。予約日時は5分後から1年後まで（日時を変えない編集は近くてもよい）。リポスト（中身の無い `renote_id`）は予約できない。保持数の上限はロール別レート制限の `scheduled_post_max_{user,moderator}`（既定10・30、admin は無制限、投稿できなかったものも数える）。
  - 実行ループ（`spawn_scheduled_post_task`、15秒ごと）は API を受けるプロセス（`api`・`all`）のそれぞれで動く。二重投稿は `posts.scheduled_post_id` の一意制約で防ぐ: 同じ予約を同時に実行しても、後から投稿を INSERT しようとした側が一意制約に拒まれて出遅れたことを知り、何もせずに終わる。投稿漏れは、投稿の INSERT と予約行の削除を同じトランザクションで行うことで防ぐ。予約行は読んだ版（`revision`）で消すので、実行中に編集・削除された予約は投稿ごと取り消され、次の周回で新しい内容を読む。「今すぐ投稿」（`POST /api/scheduled-posts/:id/publish`）も同じ経路を通る。
  - 投稿数のレート制限・一時的な障害（DB・上流の失敗）は投稿待ちのまま次の周回で試し直す（制限が解けてから投稿される）。予約日時から24時間を過ぎても投稿できていない予約、返信先の削除など時間が経っても通らない理由で拒まれた予約は、「投稿できなかった予約」（`failure_code`）にして実行を止め、予約一覧から編集・再予約・今すぐ投稿・削除させる。凍結中のアカウントの予約は消さず、実行だけを見送る。投稿・失敗のたびに本人へ WebSocket の `scheduledPostsChanged` を送る。
  - 予約中の添付はメディア GC の対象から外す（`ORPHANED_MEDIA_FILE_CONDITION` が `scheduled_posts.request` の `attachment_ids` を参照として数える）。
  - Mastodon 互換（`scheduled_at`・`/api/v1/scheduled_statuses`）と Misskey 互換（`notes/drafts/*`）は同じ共通関数を呼び、整形だけを変える（`docs/protocols.md` 7節）。
- **サーバーの文言の言語**（`seiran-api/src/i18n.rs`）: メールの件名・本文は `crates/seiran-api/locales/{言語}/mail.json`、OGP のタイトル書式・既定の説明文は同じ場所の `ogp.json` に、表示言語の8言語分を置き、`include_str!` でバイナリへ埋め込む。形式はフロントの `i18n/locales` と同じ（入れ子のキー、`{{name}}` の差し込み）で、ユーザー製の言語ファイルを配るときにフロントと同じ形で扱えるようにしている。全言語のキーと差し込み名の一致はファイルごとに単体テストが検査し、欠けたキーは英語で補う。OGP の言語は `Accept-Language` → `en`（8.1節）。メールを送る言語は次のとおり決める。
  - ブラウザの操作が契機のメール（登録のメール確認・メール変更・2FA解除・パスワードリセット・管理画面のテスト送信）: リクエストの `language`（フロントの `mailLanguage()` が送る、画面に出ている表示言語）→ `Accept-Language` を表示言語へ丸めた値 → `en`。中国語の丸めはフロントの `normalizeDetectedLanguage` と同じ。
  - ATP クライアントの操作が契機のメール（`createSession` のログイン確認コード・`requestPlcOperationSignature` の確認コード）: クライアントは画面の言語を送ってこないので、`users.language_preference` → `Accept-Language` → `en`。
  - 定期処理から後で送るメール（DID 転入の案内・警告・取り消し）: 保存した `at_migration_requests.language`（NULL なら `en`。`docs/account_migration.md` 4節）。ログイン済みユーザーへ非同期に送るメールを足すときは `users.language_preference`（NULL なら `en`）を使う。
