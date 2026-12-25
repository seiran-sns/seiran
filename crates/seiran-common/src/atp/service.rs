use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use std::sync::Arc;
use std::time::Duration;

use crate::event_bus::EventBus;
use crate::repository::post_edit::{self, PostEdit, PostEditOutcome};
use crate::repository::{ActorRepository, PgActorRepository};

use crate::atp::plc::{signing_key_from_pem, PlcError};
use crate::atp::repo::{
    build_account_frame, build_commit_frame, build_identity_frame, build_mst, build_sync_frame,
    cid_from_dagcbor, cid_from_sha256_hex, cid_from_str, cid_to_string, collect_blob_cids,
    create_commit, encode_bsky_actor_profile, encode_bsky_feed_like, encode_bsky_feed_post,
    encode_bsky_feed_repost, encode_bsky_graph_block, encode_bsky_graph_follow,
    encode_bsky_graph_list, encode_bsky_graph_listitem, encode_car, encode_chat_actor_declaration,
    encode_content_visibility_declaration, encode_generic_record, encode_notification_declaration,
    encode_seiran_actor_declaration, generate_tid, sha256_hexes_of_blob_cids, BskyEmbed, BskyFacet,
    BskyPostReply, Cid, CommitEvtOp, FeedPostRecord, RepoError, NSFW_SELF_LABEL,
};

#[derive(Debug, thiserror::Error)]
pub enum AtpCommitError {
    #[error("DB エラー: {0}")]
    Db(#[from] sqlx::Error),
    #[error("ATP リポジトリエラー: {0}")]
    Repo(#[from] RepoError),
    #[error("PLC エラー: {0}")]
    Plc(#[from] PlcError),
    #[error("アクター設定不備: {0}")]
    ActorConfig(&'static str),
    #[error("投稿は既に編集されたか削除されています")]
    PostEditRejected,
}

/// subscribeRepos WebSocket にブロードキャストするイベント
#[derive(Clone, Serialize, Deserialize)]
pub struct AtpCommitEvent {
    pub frame_bytes: Vec<u8>,
    #[allow(dead_code)]
    pub seq: i64,
}

/// Redis でプロセス間の配信をつなぐときのチャンネル名。
const ATP_EVENTS_CHANNEL: &str = "seiran:atp:events";
/// subscribeRepos の接続が読み遅れたときに保持しておくイベント数。
const ATP_EVENTS_CAPACITY: usize = 1024;

impl AtpCommitEvent {
    /// subscribeRepos へ配るイベントのバス。`redis` があれば全プロセスの接続へ配る
    /// （どのプロセスでコミットしても、どのプロセスにつないだリレーにも届く）。
    pub async fn bus(
        redis: Option<&redis::Client>,
    ) -> Result<EventBus<AtpCommitEvent>, redis::RedisError> {
        match redis {
            Some(client) => {
                EventBus::with_redis(ATP_EVENTS_CAPACITY, client, ATP_EVENTS_CHANNEL).await
            }
            None => Ok(EventBus::local(ATP_EVENTS_CAPACITY)),
        }
    }
}

/// コミット処理に渡すレコード情報
pub struct CommitRecord {
    pub collection: String,
    pub rkey: String,
    pub cbor: Vec<u8>,
    pub cid: Cid,
    pub action: &'static str,
    pub blob_cids: Vec<Cid>,
}

impl CommitRecord {
    /// レコード値の JSON をそのまま DAG-CBOR にしたレコード（参照する blob も値から拾う）。
    fn from_json(
        collection: String,
        rkey: String,
        value: &serde_json::Value,
        action: &'static str,
    ) -> Result<Self, AtpCommitError> {
        let (cbor, cid) = encode_generic_record(value)?;
        Ok(Self {
            collection,
            rkey,
            cbor,
            cid,
            action,
            blob_cids: collect_blob_cids(value),
        })
    }
}

/// コミットで MST に加える変更。
enum RepoWrite {
    Put(CommitRecord),
    Delete { collection: String, rkey: String },
}

impl RepoWrite {
    fn collection(&self) -> &str {
        match self {
            RepoWrite::Put(record) => &record.collection,
            RepoWrite::Delete { collection, .. } => collection,
        }
    }

    fn rkey(&self) -> &str {
        match self {
            RepoWrite::Put(record) => &record.rkey,
            RepoWrite::Delete { rkey, .. } => rkey,
        }
    }
}

/// 直列化失敗でコミットをやり直す上限。同じアクターへのコミットが同時に数件重なる程度を想定する。
const MAX_SERIALIZATION_RETRIES: u32 = 10;

/// コミット処理の結果。DID 転入の有効化前で書き込みを積んだだけのとき（`Announce::Firehose`
/// で `actors.atp_activation_pending`）も同じ値を返す（呼び出し側はレコードの URI を組み立てる
/// のに DID を使うだけで、コミットされたかどうかで動きを変えない）。
pub struct CommitResult {
    pub at_did: String,
}

/// 書き込みをどう扱うか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Announce {
    /// 通常のコミット。`#commit` を流す。DID 転入の有効化前のアカウント
    /// （`actors.atp_activation_pending`）では、コミットせずに `atp_deferred_writes` へ積む。
    /// 取り込んだレコードは `#commit` で流していないので、有効化（`#sync`）より前に流すと
    /// その `since`/`prevData` が Relay の知らないコミットを指して連鎖が切れ、Relay に拒まれる。
    Firehose,
    /// リポジトリだけを更新し、`#commit` を出さない。DID 転入で取り込むレコードに使う。
    /// 取り込むレコードは転入元で既に Relay/AppView に載っているので、1件ずつ作り直しとして
    /// 流すと、大量のいいね・フォローを短時間に作ったのと同じに見える。取り込み後の状態は
    /// `activate_migrated_account` の `#sync` でまとめて知らせる。
    Silent,
    /// 有効化の後、積んであった書き込み（`atp_deferred_writes.id`）を通常のコミットとして流す。
    /// 積んだ行の削除も同じトランザクションで行い、同じ書き込みを二度流さない。
    Drain(i64),
}

/// 流そうとしている積んだ書き込み（`drained_write_is_moot` の引数）。
struct DrainedWrite<'a> {
    actor_id: i64,
    deferred_id: i64,
    /// 流す前のリポジトリのキーと CID。
    entries: &'a [(String, Cid)],
    entry_key: &'a str,
    write: &'a RepoWrite,
    post_id: Option<i64>,
}

/// `try_apply_write` の結果。
enum WriteOutcome {
    /// コミットした。firehose に流すなら `(seq, フレーム)` を持つ。
    Committed(CommitResult, Option<(i64, Vec<u8>)>),
    /// 有効化前なので積んだ、または積んであった書き込みが不要になって捨てた。
    Deferred(CommitResult),
}

/// `atp_blocks` へ新規ブロックを一括INSERTする。コミットのたびに数個〜数十個の
/// ブロックが生じるため、1件ずつ`INSERT`するとラウンドトリップがブロック数分かかる。
/// `UNNEST`で配列を展開し1回のクエリにまとめる。
async fn insert_blocks(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    actor_id: i64,
    blocks: &[(Cid, Vec<u8>)],
) -> Result<(), sqlx::Error> {
    if blocks.is_empty() {
        return Ok(());
    }
    let cids: Vec<String> = blocks.iter().map(|(cid, _)| cid_to_string(cid)).collect();
    let actor_ids: Vec<i64> = vec![actor_id; blocks.len()];
    let bytes: Vec<Vec<u8>> = blocks.iter().map(|(_, b)| b.clone()).collect();
    sqlx::query(
        "INSERT INTO atp_blocks (cid, actor_id, bytes)
         SELECT * FROM UNNEST($1::text[], $2::bigint[], $3::bytea[])
         ON CONFLICT (cid, actor_id) DO NOTHING",
    )
    .bind(&cids)
    .bind(&actor_ids)
    .bind(&bytes)
    .execute(&mut **tx)
    .await
    .map(|_| ())
}

/// `BskyEmbed` が参照するblob（画像/動画/外部カードサムネイル）のCIDを列挙する。
/// `CommitRecord::blob_cids`（MSTコミットに含めるblobの一覧）の算出に使う。
fn blob_cids_for_embed(embed: &Option<BskyEmbed>) -> Vec<Cid> {
    match embed {
        Some(BskyEmbed::Images(images)) => images
            .iter()
            .filter_map(|img| cid_from_sha256_hex(&img.sha256_hex).ok())
            .collect(),
        Some(BskyEmbed::Video { cid, .. }) => cid_from_str(cid).ok().into_iter().collect(),
        Some(BskyEmbed::External {
            thumb: Some(thumb), ..
        }) => cid_from_sha256_hex(&thumb.sha256_hex)
            .ok()
            .into_iter()
            .collect(),
        Some(BskyEmbed::External { thumb: None, .. }) | Some(BskyEmbed::Record { .. }) | None => {
            Vec::new()
        }
        Some(BskyEmbed::RecordWithMedia { media, .. }) => blob_cids_for_media(media),
    }
}

/// `blob_cids_for_embed`の`media`（`Images`/`Video`/`External`のいずれか）専用版。
fn blob_cids_for_media(media: &BskyEmbed) -> Vec<Cid> {
    match media {
        BskyEmbed::Images(images) => images
            .iter()
            .filter_map(|img| cid_from_sha256_hex(&img.sha256_hex).ok())
            .collect(),
        BskyEmbed::Video { cid, .. } => cid_from_str(cid).ok().into_iter().collect(),
        BskyEmbed::External {
            thumb: Some(thumb), ..
        } => cid_from_sha256_hex(&thumb.sha256_hex)
            .ok()
            .into_iter()
            .collect(),
        BskyEmbed::External { thumb: None, .. }
        | BskyEmbed::Record { .. }
        | BskyEmbed::RecordWithMedia { .. } => Vec::new(),
    }
}

/// ATPコミット（`commit_post`）用の`seiranPost`拡張オブジェクトを組み立てる（#237）。
/// `counterpartPostId`（AP object id）は投稿作成時点でローカル生成済み・常に確定しているため、
/// AP側（`counterpartPostId`が未確定ならUpdate(Note)で後から補完）と異なり毎回必ず同梱できる。
/// 投稿者がまだAP側の識別子（`ap_uri`）を持たない異常系は実運用上あり得ない
/// （ローカルアクターは登録時に`insert_local_actor_row`が`ap_uri`を必ず設定する）ため、
/// 取得できなければログのみでseiranPost自体を諦める（コミット自体は失敗させない）。
///
/// `posts.body`（DBの生プレーンテキスト）はドメイン省略のローカル短縮メンション（`@user`）を
/// そのまま含みうる。これを`seiranPost.body`へ生のまま埋め込むと、受信側の他seiranサーバーでは
/// 別ユーザーへのメンションと誤認される（AP側`build_seiran_post_for_basis`と同種）。このため`commit_post`が渡す`text`
/// （`convert_mentions_for_bsky`変換済み、ATPハンドル形式`@user.domain`）は使わず、AP側と表記を
/// 揃えるためここで改めて`convert_mentions_for_ap`（Fediverse形式`@user@domain`）を掛け直す。
async fn build_seiran_post_for_atp_commit(
    pool: &PgPool,
    post_id: i64,
    local_domain: &str,
    http_client: &reqwest::Client,
) -> Option<crate::seiran_post::SeiranPost> {
    let row = sqlx::query(
        "SELECT p.body, p.language, p.visibility::text AS visibility, p.content_warning,
                p.emoji_map, p.poll, p.ap_object_id, a.ap_uri
         FROM posts p
         JOIN actors a ON a.id = p.actor_id
         WHERE p.id = $1",
    )
    .bind(post_id)
    .fetch_optional(pool)
    .await
    .ok()??;

    let ap_uri: Option<String> = row.try_get("ap_uri").ok().flatten();
    let Some(counterpart_author_id) = ap_uri else {
        tracing::warn!(
            "[build_seiran_post_for_atp_commit] actorがap_uri未設定のためseiranPostを省略 post_id={}",
            post_id
        );
        return None;
    };

    let raw_body: String = row.try_get("body").unwrap_or_default();
    let (qualified_body, _mentions) =
        crate::mention::convert_mentions_for_ap(&raw_body, local_domain, pool, http_client).await;

    let (attachments, link_cards) =
        crate::seiran_post::fetch_attachments_and_link_cards(pool, post_id)
            .await
            .unwrap_or_default();

    Some(crate::seiran_post::SeiranPost {
        history: Vec::new(),
        body: qualified_body,
        language: row.try_get("language").ok().flatten(),
        visibility: row
            .try_get("visibility")
            .unwrap_or_else(|_| "public".to_string()),
        content_warning: row.try_get("content_warning").ok().flatten(),
        emoji_map: row
            .try_get("emoji_map")
            .unwrap_or_else(|_| serde_json::json!({})),
        poll: row.try_get("poll").ok().flatten(),
        counterpart_post_id: row.try_get("ap_object_id").ok().flatten(),
        counterpart_author_id,
        attachments,
        link_cards,
    })
}

/// コミットと同じトランザクションで更新する`posts`の行。
#[derive(Clone, Copy)]
struct PostLink<'a> {
    /// ATP の列（`at_uri`/`at_cid`/`at_rkey`）を更新する投稿。
    post_id: Option<i64>,
    /// 投稿の編集なら、その内容。
    edit: Option<&'a PostEdit<'a>>,
}

impl From<Option<i64>> for PostLink<'_> {
    fn from(post_id: Option<i64>) -> Self {
        Self {
            post_id,
            edit: None,
        }
    }
}

pub struct AtpCommitService {
    pool: PgPool,
    events: Arc<EventBus<AtpCommitEvent>>,
    http_client: Arc<reqwest::Client>,
    /// `seiranPost.body`（#237）のローカルメンション完全修飾（`build_seiran_post_for_atp_commit`
    /// 参照）に使う。AP側と表記を揃えるため`convert_mentions_for_bsky`ではなく
    /// `convert_mentions_for_ap`（Fediverse形式 `@user@domain`）を使う。
    local_domain: crate::LocalDomain,
}

/// `AtpCommitService::commit_like` でコミットする Like（`app.bsky.feed.like`）の内容。
#[derive(Clone, Copy)]
pub struct LikeCommit<'a> {
    /// 対象の`posts.id`。
    pub post_id: i64,
    pub target_at_uri: &'a str,
    pub target_at_cid: &'a str,
    /// 非標準の拡張フィールドとして載せる絵文字。
    pub emoji: Option<&'a str>,
    /// `reactions.id`（firehose で戻ってきた際の通知重複排除トークン）。
    pub reaction_id: i64,
}

/// `AtpCommitService::commit_profile` でコミットするプロフィール（`app.bsky.actor.profile`）。
/// 画像は（sha256_hex, mime_type, size）、ピン留め投稿は strongRef（uri, cid）。
pub struct ProfileCommit<'a> {
    pub display_name: &'a str,
    pub description: Option<&'a str>,
    pub avatar_media: Option<(String, String, i64)>,
    pub banner_media: Option<(String, String, i64)>,
    pub pinned_post: Option<(String, String)>,
}

impl<'a> ProfileCommit<'a> {
    /// 表示名のみのプロフィール（新規登録時）。
    pub fn new(display_name: &'a str) -> Self {
        Self {
            display_name,
            description: None,
            avatar_media: None,
            banner_media: None,
            pinned_post: None,
        }
    }
}

/// `AtpCommitService::commit_post` でコミットする投稿（`app.bsky.feed.post`）の内容。
pub struct PostCommit<'a> {
    /// 対応する`posts.id`（コミット後に`posts`の ATP 列を更新する）。
    pub post_id: i64,
    pub text: &'a str,
    pub facets: Vec<BskyFacet>,
    /// 画像・引用（`BskyEmbed::Record`でBskyネイティブ引用、`External`でURLカード）等。
    pub embed: Option<BskyEmbed>,
    /// リプライ投稿の`reply`フィールド。
    pub reply: Option<BskyPostReply>,
    /// 投稿の言語（`langs`フィールドに1件の配列として設定、`None`なら省略。Bskyのみの概念）。
    pub lang: Option<String>,
}

impl AtpCommitService {
    pub fn new(
        pool: PgPool,
        events: Arc<EventBus<AtpCommitEvent>>,
        http_client: Arc<reqwest::Client>,
        local_domain: crate::LocalDomain,
    ) -> Self {
        Self {
            pool,
            events,
            http_client,
            local_domain,
        }
    }

    pub fn events(&self) -> &Arc<EventBus<AtpCommitEvent>> {
        &self.events
    }

    fn publish_event(&self, event: AtpCommitEvent) {
        self.events.publish(event);
    }

    /// ドメインは `.env` の `LOCAL_DOMAIN` ではなく確定済みの `LocalDomain` から取る
    /// （初回セットアップの Host ヘッダーで確定したインストールは `LOCAL_DOMAIN` を持たず、
    /// env を見ると requestCrawl が一度も送られず Relay に発見されない）。未確定（シングル
    /// ホストモード）は連合しないので送らない。
    fn spawn_request_crawl(&self) {
        if self.local_domain.is_confirmed() {
            let local_domain = self.local_domain.as_str().to_string();
            // ATP_RELAY_URL はカンマ区切りで複数指定でき、全てへ並行して requestCrawl する。
            // 未設定時は本番の Bsky 公式リレーのみ（従来通りの挙動）。ローカル調査用に自前の
            // relay 実装を並行稼働させる場合は
            // ATP_RELAY_URL=https://bsky.network,http://localhost:2470 のように追加する。
            let relay_base_raw = std::env::var("ATP_RELAY_URL")
                .unwrap_or_else(|_| "https://bsky.network".to_string());
            let relay_bases: Vec<String> = relay_base_raw
                .split(',')
                .map(|s| s.trim().trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty())
                .collect();
            for relay_base in relay_bases {
                let http_client = Arc::clone(&self.http_client);
                let local_domain = local_domain.clone();
                tokio::spawn(async move {
                    let url = format!("{}/xrpc/com.atproto.sync.requestCrawl", relay_base);
                    match http_client
                        .post(&url)
                        .json(&serde_json::json!({"hostname": local_domain}))
                        .send()
                        .await
                    {
                        Ok(res) => tracing::info!("[atp] requestCrawl({}) → {}", url, res.status()),
                        Err(e) => tracing::error!("[atp] requestCrawl({}) 失敗: {}", url, e),
                    }
                });
            }
        }
    }

    /// 指定アクターの全 ATP レコードを MST 構築用エントリとしてロードする。
    async fn load_atp_entries(
        conn: &mut sqlx::PgConnection,
        actor_id: i64,
    ) -> Result<Vec<(String, Cid)>, AtpCommitError> {
        let post_rows = sqlx::query(
            "SELECT at_rkey, at_cid FROM posts
             WHERE actor_id = $1 AND at_rkey IS NOT NULL AND at_cid IS NOT NULL AND deleted_at IS NULL",
        )
        .bind(actor_id)
        .fetch_all(&mut *conn)
        .await?;

        let record_rows =
            sqlx::query("SELECT collection, rkey, cid FROM atp_records WHERE actor_id = $1")
                .bind(actor_id)
                .fetch_all(&mut *conn)
                .await?;

        let mut entries = Vec::new();
        for row in &post_rows {
            let rk: String = row.try_get("at_rkey")?;
            let cid_str: String = row.try_get("at_cid")?;
            let cid = cid_from_str(&cid_str)?;
            entries.push((format!("app.bsky.feed.post/{}", rk), cid));
        }
        for row in &record_rows {
            let col: String = row.try_get("collection")?;
            let rk: String = row.try_get("rkey")?;
            let cid_str: String = row.try_get("cid")?;
            let cid = cid_from_str(&cid_str)?;
            entries.push((format!("{}/{}", col, rk), cid));
        }
        Ok(entries)
    }

    /// レコードを追加・更新するコミット。`post_id` を指定すると、同じトランザクションで
    /// `posts.at_uri/at_cid/at_rkey` も更新する。
    async fn commit_record_inner(
        &self,
        actor_id: i64,
        record: CommitRecord,
        now: DateTime<Utc>,
        post_id: Option<i64>,
    ) -> Result<CommitResult, AtpCommitError> {
        self.apply_write(
            actor_id,
            &RepoWrite::Put(record),
            now,
            PostLink::from(post_id),
            Announce::Firehose,
        )
        .await
    }

    /// 共通コミットパイプライン。リポジトリの先頭（`actors.at_repo_*`）とレコード一覧の
    /// 読み取りから書き込みまでを1つの SERIALIZABLE トランザクションで行い、直列化失敗なら
    /// 頭からやり直す。同じアクターへのコミットが並行すると（同一プロセス内でも、無停止更新で
    /// 新旧2プロセスが重なっている間でも）、両方が同じ prev から rev を作ってリポジトリが分岐する。
    async fn apply_write(
        &self,
        actor_id: i64,
        write: &RepoWrite,
        now: DateTime<Utc>,
        post: PostLink<'_>,
        announce: Announce,
    ) -> Result<CommitResult, AtpCommitError> {
        let mut attempt = 1;
        loop {
            match self
                .try_apply_write(actor_id, write, now, post, announce)
                .await
            {
                Ok(WriteOutcome::Committed(result, frame)) => {
                    if let Some((seq, frame_bytes)) = frame {
                        self.publish_event(AtpCommitEvent { frame_bytes, seq });
                    }
                    return Ok(result);
                }
                Ok(WriteOutcome::Deferred(result)) => return Ok(result),
                Err(AtpCommitError::Db(e))
                    if crate::db::is_serialization_failure(&e)
                        && attempt < MAX_SERIALIZATION_RETRIES =>
                {
                    tracing::warn!(
                        "[atp] コミットが競合したためやり直します actor_id={} attempt={}/{}: {}",
                        actor_id,
                        attempt,
                        MAX_SERIALIZATION_RETRIES,
                        e
                    );
                    tokio::time::sleep(Duration::from_millis(20 * u64::from(attempt))).await;
                    attempt += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// MST 構築 → commit 署名 → CAR 生成 → atp_blocks 保存 → actors 更新
    /// → atp_records 反映 → atp_repo_events 記録までを1トランザクションで行い、
    /// コミット結果と subscribeRepos へ流すフレームを返す（`Announce::Silent` では
    /// atp_repo_events に記録せず、フレームも返さない）。有効化前のアカウントへの
    /// `Announce::Firehose` は、コミットせずに積む（`defer_write`）。
    async fn try_apply_write(
        &self,
        actor_id: i64,
        write: &RepoWrite,
        now: DateTime<Utc>,
        post: PostLink<'_>,
        announce: Announce,
    ) -> Result<WriteOutcome, AtpCommitError> {
        let PostLink { post_id, edit } = post;
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
            .execute(&mut *tx)
            .await?;

        // ① アクター情報取得
        let actor_row = sqlx::query(
            "SELECT at_did, at_signing_key_pem, at_repo_cid, at_repo_rev, at_repo_data_cid,
                    atp_activation_pending
             FROM actors WHERE id = $1",
        )
        .bind(actor_id)
        .fetch_one(&mut *tx)
        .await?;

        let at_did: String = actor_row
            .try_get::<Option<String>, _>("at_did")?
            .ok_or(AtpCommitError::ActorConfig("at_did が未設定"))?;
        let activation_pending: bool = actor_row.try_get("atp_activation_pending")?;
        if let (Some(post_id), Some(edit)) = (post_id, edit) {
            // 積んでおくと、流す頃には Bluesky が編集を受け付ける期限（投稿から5分）を過ぎる。
            if activation_pending {
                return Err(AtpCommitError::ActorConfig("転入の有効化前は編集できない"));
            }
            let outcome = post_edit::apply_post_edit_in(&mut tx, post_id, edit).await?;
            if !matches!(outcome, PostEditOutcome::Applied { .. }) {
                return Err(AtpCommitError::PostEditRejected);
            }
        }
        if announce == Announce::Firehose && activation_pending {
            Self::defer_write(&mut tx, actor_id, write, post_id).await?;
            tx.commit().await?;
            return Ok(WriteOutcome::Deferred(CommitResult { at_did }));
        }
        let signing_key_pem: String = actor_row
            .try_get::<Option<String>, _>("at_signing_key_pem")?
            .ok_or(AtpCommitError::ActorConfig("at_signing_key_pem が未設定"))?;
        let prev_commit_cid_str: Option<String> =
            actor_row.try_get::<Option<String>, _>("at_repo_cid")?;
        let prev_rev: Option<String> = actor_row.try_get::<Option<String>, _>("at_repo_rev")?;
        let prev_data_cid_str: Option<String> =
            actor_row.try_get::<Option<String>, _>("at_repo_data_cid")?;

        // ② 署名鍵をロード
        let signing_key = signing_key_from_pem(&signing_key_pem)?;

        // ③ 既存エントリをロードして対象キーを差し替える
        // 同一キー（例: app.bsky.actor.profile/self の再コミット）が既に存在する場合は
        // 古いエントリを取り除いてから積む。取り除かずに push すると MST に同一キーが
        // 2つ入ってしまい、AppView がリジェクトする不正な木になる。
        let mut entries = Self::load_atp_entries(&mut tx, actor_id).await?;
        let entry_key = format!("{}/{}", write.collection(), write.rkey());
        if let Announce::Drain(deferred_id) = announce {
            // 先に積んだ行を消す。消せなければ別の処理が先に流したので、何もしない
            // （トランザクションを捨てる）。
            if !Self::delete_deferred_write(&mut tx, deferred_id).await? {
                return Ok(WriteOutcome::Deferred(CommitResult { at_did }));
            }
            let moot = Self::drained_write_is_moot(
                &mut tx,
                DrainedWrite {
                    actor_id,
                    deferred_id,
                    entries: &entries,
                    entry_key: &entry_key,
                    write,
                    post_id,
                },
            )
            .await?;
            if moot {
                tx.commit().await?;
                return Ok(WriteOutcome::Deferred(CommitResult { at_did }));
            }
        }
        entries.retain(|(k, _)| k != &entry_key);
        if let RepoWrite::Put(record) = write {
            entries.push((entry_key.clone(), record.cid));
        }
        entries.sort_by(|(a, _), (b, _)| a.cmp(b));

        // ④ MST 構築
        let (mst_root, mst_blocks) = build_mst(&entries)?;

        // ⑤ commit 生成・P-256 署名
        let new_rev = generate_tid();
        let prev_cid_parsed = prev_commit_cid_str
            .as_deref()
            .and_then(|s| cid_from_str(s).ok());
        let prev_data_cid_parsed = prev_data_cid_str
            .as_deref()
            .and_then(|s| cid_from_str(s).ok());
        let (commit_cid, commit_cbor) =
            create_commit(&at_did, &new_rev, mst_root, prev_cid_parsed, &signing_key)?;

        // ⑥ CAR エンコード（削除ではレコードのブロックを含まない）
        let mut new_blocks = mst_blocks;
        if let RepoWrite::Put(record) = write {
            new_blocks.push((record.cid, record.cbor.clone()));
        }
        new_blocks.push((commit_cid, commit_cbor));
        let diff_car = encode_car(&commit_cid, &new_blocks)?;

        let commit_cid_str = cid_to_string(&commit_cid);
        let mst_root_cid_str = cid_to_string(&mst_root);

        // ⑦ atp_blocks INSERT
        insert_blocks(&mut tx, actor_id, &new_blocks).await?;

        // ⑧ actors UPDATE
        sqlx::query("UPDATE actors SET at_repo_cid = $1, at_repo_rev = $2, at_repo_data_cid = $3 WHERE id = $4")
            .bind(&commit_cid_str)
            .bind(&new_rev)
            .bind(&mst_root_cid_str)
            .bind(actor_id)
            .execute(&mut *tx)
            .await?;

        // ⑨ atp_records 反映
        let (ops_json, ws_ops, blob_cids) = match write {
            RepoWrite::Put(record) => {
                let record_cid_str = cid_to_string(&record.cid);
                // 投稿は posts テーブルで管理するため atp_records に入れない。入れると
                // load_atp_entries で posts テーブルとの二重取得になり MST に重複キーが生じて
                // AppView に拒否される。
                if record.collection != "app.bsky.feed.post" {
                    sqlx::query(
                        "INSERT INTO atp_records (actor_id, collection, rkey, cid) VALUES ($1, $2, $3, $4)
                         ON CONFLICT (actor_id, collection, rkey) DO UPDATE SET cid = EXCLUDED.cid",
                    )
                    .bind(actor_id)
                    .bind(&record.collection)
                    .bind(&record.rkey)
                    .bind(&record_cid_str)
                    .execute(&mut *tx)
                    .await?;
                }
                if let Some(pid) = post_id {
                    let at_uri = format!("at://{}/app.bsky.feed.post/{}", at_did, record.rkey);
                    sqlx::query(
                        "UPDATE posts SET at_uri = $1, at_cid = $2, at_rkey = $3 WHERE id = $4",
                    )
                    .bind(&at_uri)
                    .bind(&record_cid_str)
                    .bind(&record.rkey)
                    .bind(pid)
                    .execute(&mut *tx)
                    .await?;
                    // URLカードのサムネイルは post_attachments に載らないので、ここで参照を
                    // 残さないと孤立ファイルGCに消されて getBlob が 404 になる。
                    crate::repository::maintenance::insert_post_record_blobs(
                        &mut *tx,
                        pid,
                        &sha256_hexes_of_blob_cids(&record.blob_cids),
                    )
                    .await?;
                }
                (
                    serde_json::json!([{
                        "action": record.action,
                        "path": entry_key,
                        "cid": record_cid_str,
                    }]),
                    vec![CommitEvtOp {
                        action: record.action.to_string(),
                        path: entry_key,
                        cid: Some(record.cid),
                    }],
                    record.blob_cids.as_slice(),
                )
            }
            RepoWrite::Delete { collection, rkey } => {
                sqlx::query(
                    "DELETE FROM atp_records WHERE actor_id = $1 AND collection = $2 AND rkey = $3",
                )
                .bind(actor_id)
                .bind(collection)
                .bind(rkey)
                .execute(&mut *tx)
                .await?;
                (
                    serde_json::json!([{"action": "delete", "path": entry_key}]),
                    vec![CommitEvtOp {
                        action: "delete".to_string(),
                        path: entry_key,
                        cid: None,
                    }],
                    &[][..],
                )
            }
        };

        if announce == Announce::Silent {
            tx.commit().await?;
            return Ok(WriteOutcome::Committed(CommitResult { at_did }, None));
        }

        // ⑩ atp_repo_events INSERT → seq 取得
        let event_row = sqlx::query(
            "INSERT INTO atp_repo_events
             (actor_id, did, commit_cid, prev_cid, rev, since_rev, car_bytes, ops_json)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             RETURNING id",
        )
        .bind(actor_id)
        .bind(&at_did)
        .bind(&commit_cid_str)
        .bind(prev_commit_cid_str.as_deref())
        .bind(&new_rev)
        .bind(prev_rev.as_deref())
        .bind(diff_car.as_slice())
        .bind(&ops_json)
        .fetch_one(&mut *tx)
        .await?;
        let seq: i64 = event_row.try_get("id")?;

        // フレームを生成して zstd 圧縮し、同一 tx 内で frame_bytes を保存する。
        // tx.commit() 前に行うことで、フレームバイト列と他のレコードの atomicity を保つ。
        let time_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let frame_opt = build_commit_frame(&crate::atp::repo::CommitFrame {
            seq,
            did: &at_did,
            commit_cid: &commit_cid,
            prev_cid: prev_cid_parsed.as_ref(),
            rev: &new_rev,
            since: prev_rev.as_deref(),
            car_bytes: &diff_car,
            ops: &ws_ops,
            blob_cids,
            time: &time_str,
            prev_data: prev_data_cid_parsed.as_ref(),
        })
        .ok();
        if let Some(ref frame) = frame_opt {
            if let Ok(compressed) = zstd::encode_all(&frame[..], 3) {
                sqlx::query("UPDATE atp_repo_events SET frame_bytes = $1 WHERE id = $2")
                    .bind(&compressed)
                    .bind(seq)
                    .execute(&mut *tx)
                    .await?;
            }
        }

        tx.commit().await?;

        Ok(WriteOutcome::Committed(
            CommitResult { at_did },
            frame_opt.map(|frame| (seq, frame)),
        ))
    }

    /// 有効化前のアカウントへの書き込みを、コミットせずに `atp_deferred_writes` へ積む。
    /// まだ積んだままの同じキーへの書き込みがあれば、削除はそれらを打ち消すだけで済むことがある
    /// が、リポジトリに既にあるレコードの削除でもありうるので、判定は流すとき
    /// （`drained_write_is_moot`）に任せて、ここでは順番どおり積むだけにする。
    async fn defer_write(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        actor_id: i64,
        write: &RepoWrite,
        post_id: Option<i64>,
    ) -> Result<(), AtpCommitError> {
        let (action, cbor, blob_cids): (&str, Option<&[u8]>, Vec<String>) = match write {
            RepoWrite::Put(record) => (
                record.action,
                Some(record.cbor.as_slice()),
                record.blob_cids.iter().map(cid_to_string).collect(),
            ),
            RepoWrite::Delete { .. } => ("delete", None, Vec::new()),
        };
        sqlx::query(
            "INSERT INTO atp_deferred_writes
             (actor_id, collection, rkey, action, record_cbor, blob_cids, post_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(actor_id)
        .bind(write.collection())
        .bind(write.rkey())
        .bind(action)
        .bind(cbor)
        .bind(&blob_cids)
        .bind(post_id)
        .execute(&mut **tx)
        .await?;
        tracing::info!(
            "[atp] 転入の有効化前のため書き込みを積みました: actor_id={}, {} {}/{}",
            actor_id,
            action,
            write.collection(),
            write.rkey()
        );
        Ok(())
    }

    /// 積んであった書き込みが、流す時点ではもう不要か。次のものは流さない。
    /// - リポジトリに無いレコードの削除。Relay は存在しないキーの削除を連鎖の検証で拒む。
    /// - 後で削除も積まれているレコードの作成・更新。流しても直後に消すだけなので省く
    ///   （作成も積んだままだったなら、続く削除も「リポジトリに無いレコードの削除」で省かれる）。
    /// - 作成後に消された投稿の作成。投稿の削除は ATP の列（`posts.at_rkey`）を見て削除を
    ///   積むので、まだ列の無い積んだ投稿には削除が積まれない。
    async fn drained_write_is_moot(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        w: DrainedWrite<'_>,
    ) -> Result<bool, AtpCommitError> {
        if matches!(w.write, RepoWrite::Delete { .. }) {
            return Ok(!w.entries.iter().any(|(k, _)| k == w.entry_key));
        }
        let deleted_later: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                 SELECT 1 FROM atp_deferred_writes
                 WHERE actor_id = $1 AND collection = $2 AND rkey = $3
                   AND action = 'delete' AND id > $4)",
        )
        .bind(w.actor_id)
        .bind(w.write.collection())
        .bind(w.write.rkey())
        .bind(w.deferred_id)
        .fetch_one(&mut **tx)
        .await?;
        if deleted_later {
            return Ok(true);
        }
        let Some(post_id) = w.post_id else {
            return Ok(false);
        };
        let live: Option<bool> =
            sqlx::query_scalar("SELECT deleted_at IS NULL FROM posts WHERE id = $1")
                .bind(post_id)
                .fetch_optional(&mut **tx)
                .await?;
        Ok(live != Some(true))
    }

    /// 積んだ行を消す。消せたら true。
    async fn delete_deferred_write(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        deferred_id: i64,
    ) -> Result<bool, AtpCommitError> {
        let res = sqlx::query("DELETE FROM atp_deferred_writes WHERE id = $1")
            .bind(deferred_id)
            .execute(&mut **tx)
            .await?;
        Ok(res.rows_affected() == 1)
    }

    /// 外部ATクライアントの `com.atproto.repo.createRecord`/`putRecord` 用。
    /// 任意コレクションのレコードJSONをそのままコミットする。`app.bsky.feed.post` は
    /// 画像/動画embed組み立て等の投稿専用ロジックを経由する `commit_post` を使うこと
    /// （このメソッドはレコード値をそのままDAG-CBORエンコードするだけで、`posts` テーブルの
    /// 更新も行わない）。
    /// 戻り値は `(コミット結果, 作成したレコード自体のCID)`。`CommitResult::commit_cid` は
    /// リポジトリ全体のcommit CIDであり、`createRecord`/`putRecord` のレスポンスが返すべき
    /// 「レコードのCID」とは別物のため、レコードCIDを別途返す。
    pub async fn commit_generic_record(
        &self,
        actor_id: i64,
        collection: String,
        rkey: String,
        value: &serde_json::Value,
        action: &'static str,
        now: DateTime<Utc>,
    ) -> Result<(CommitResult, Cid), AtpCommitError> {
        let record = CommitRecord::from_json(collection, rkey, value, action)?;
        let cid = record.cid;
        let result = self
            .commit_record_inner(actor_id, record, now, None)
            .await?;
        self.spawn_request_crawl();
        Ok((result, cid))
    }

    /// `com.atproto.repo.createRecord`/`putRecord` で `app.bsky.feed.post` を受けた場合の
    /// 専用コミット。クライアントが既に完成させた `record` JSON（text/facets/embed/reply等）を
    /// そのままDAG-CBORエンコードしてコミットする点が `commit_post` と異なる（`commit_post` は
    /// seiranネイティブ投稿API向けに、DB上の添付情報から embed を再構築する）。`posts` テーブルの
    /// `at_uri`/`at_cid`/`at_rkey` 更新は `commit_record_inner` に `post_id` を渡すことで行う。
    pub async fn commit_post_record(
        &self,
        actor_id: i64,
        post_id: i64,
        rkey: String,
        value: &serde_json::Value,
        action: &'static str,
        now: DateTime<Utc>,
    ) -> Result<(CommitResult, Cid), AtpCommitError> {
        let record =
            CommitRecord::from_json("app.bsky.feed.post".to_string(), rkey, value, action)?;
        let cid = record.cid;
        let result = self
            .commit_record_inner(actor_id, record, now, Some(post_id))
            .await?;
        self.spawn_request_crawl();
        Ok((result, cid))
    }

    /// 自分の投稿の編集を、`posts`への反映と同じトランザクションでコミットする。片方だけが残ると、
    /// 編集は1回しかできないので、手元と Bluesky の本文が食い違ったまま直せなくなる。
    /// 既に編集・削除されていれば `PostEditRejected`。
    pub async fn commit_post_edit(
        &self,
        actor_id: i64,
        post_id: i64,
        rkey: &str,
        record: &serde_json::Value,
        edit: &PostEdit<'_>,
    ) -> Result<Cid, AtpCommitError> {
        let record = CommitRecord::from_json(
            "app.bsky.feed.post".to_string(),
            rkey.to_string(),
            record,
            "update",
        )?;
        let cid = record.cid;
        self.apply_write(
            actor_id,
            &RepoWrite::Put(record),
            edit.edited_at,
            PostLink {
                post_id: Some(post_id),
                edit: Some(edit),
            },
            Announce::Firehose,
        )
        .await?;
        self.spawn_request_crawl();
        Ok(cid)
    }

    /// DID 転入で取り込むレコードを、firehose に流さずにリポジトリへ入れる（`Announce::Silent`）。
    /// `post_id` を渡すと `commit_post_record` と同じく `posts` の ATP 列も更新する。
    /// 取り込み後の状態は `activate_migrated_account` で知らせる。
    pub async fn import_record(
        &self,
        actor_id: i64,
        collection: String,
        rkey: String,
        value: &serde_json::Value,
        post_id: Option<i64>,
        now: DateTime<Utc>,
    ) -> Result<CommitResult, AtpCommitError> {
        let record = CommitRecord::from_json(collection, rkey, value, "create")?;
        self.apply_write(
            actor_id,
            &RepoWrite::Put(record),
            now,
            PostLink::from(post_id),
            Announce::Silent,
        )
        .await
    }

    /// ポスト作成コミット（posts テーブル更新を追加）。通常投稿・引用投稿（`embed` に
    /// `BskyEmbed::Record`/`External`）・CW 投稿など、`app.bsky.feed.post` を作る全経路で使う
    pub async fn commit_post(
        &self,
        actor_id: i64,
        post: PostCommit<'_>,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        let PostCommit {
            post_id,
            text,
            facets,
            embed,
            reply,
            lang,
        } = post;
        let rkey = generate_tid();
        let created_at_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

        let seiran_post = build_seiran_post_for_atp_commit(
            &self.pool,
            post_id,
            self.local_domain.as_str(),
            &self.http_client,
        )
        .await;
        let blob_cids = blob_cids_for_embed(&embed);
        // Bluesky は添付ごとではなく投稿単位でしかラベルを付けられないので、NSFW 指定の
        // 添付が1つでもあれば投稿全体に `sexual` を付ける。読み取りに失敗したら付けない
        // （投稿自体は止めない）。
        let has_sensitive =
            crate::repository::note_extras::post_has_sensitive_attachment(&self.pool, post_id)
                .await
                .unwrap_or_else(|e| {
                    tracing::warn!("[atp] NSFW 指定の確認に失敗: post_id={post_id}: {e}");
                    false
                });
        let self_labels = if has_sensitive {
            vec![NSFW_SELF_LABEL.to_string()]
        } else {
            vec![]
        };
        let (record_cbor, record_cid) = encode_bsky_feed_post(FeedPostRecord {
            text,
            created_at_rfc3339: &created_at_str,
            facets,
            embed,
            reply,
            lang,
            seiran_post,
            self_labels,
        })?;
        let record_cid_str = cid_to_string(&record_cid);

        let record = CommitRecord {
            collection: "app.bsky.feed.post".to_string(),
            rkey: rkey.clone(),
            cbor: record_cbor,
            cid: record_cid,
            action: "create",
            blob_cids,
        };

        let result = self
            .commit_record_inner(actor_id, record, now, Some(post_id))
            .await?;

        let at_uri = format!("at://{}/app.bsky.feed.post/{}", result.at_did, rkey);
        tracing::info!(
            "[atp] commit 完了: at_uri={}, cid={}",
            at_uri,
            record_cid_str
        );
        self.spawn_request_crawl();
        Ok(())
    }

    /// Bsky リポストコミット（`app.bsky.feed.repost` レコードを ATP リポジトリにコミット）。
    ///
    /// `at_uri` / `at_cid` は元ポストの ATP URI と CID。
    /// posts テーブルを更新しない（リポストは atp_records で管理）。
    pub async fn commit_repost(
        &self,
        actor_id: i64,
        at_uri: &str,
        at_cid: &str,
        now: DateTime<Utc>,
        post_id: Option<i64>,
    ) -> Result<(), AtpCommitError> {
        let rkey = generate_tid();
        let created_at_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

        let (record_cbor, record_cid) = encode_bsky_feed_repost(at_uri, at_cid, &created_at_str)?;

        let record = CommitRecord {
            collection: "app.bsky.feed.repost".to_string(),
            rkey: rkey.clone(),
            cbor: record_cbor,
            cid: record_cid,
            action: "create",
            blob_cids: vec![],
        };

        self.commit_record_inner(actor_id, record, now, None)
            .await?;

        if let Some(pid) = post_id {
            sqlx::query("UPDATE posts SET atp_repost_rkey = $1 WHERE id = $2")
                .bind(&rkey)
                .bind(pid)
                .execute(&self.pool)
                .await?;
        }

        tracing::info!(
            "[atp] repost commit 完了: actor_id={}, rkey={}",
            actor_id,
            rkey
        );
        self.spawn_request_crawl();
        Ok(())
    }

    /// `app.bsky.feed.like` レコードをコミットする（リアクション連携）。
    /// ATP には絵文字リアクションの概念が無いため、どの絵文字でも Like として送る。
    /// `emoji` は非標準の拡張フィールドとしてベストエフォートで載せる。
    /// `reaction_id`（`reactions.id`）も非標準拡張フィールドとして載せ、このLikeが自分自身の
    /// firehose経由で戻ってきた際に通知の重複排除トークンとして使う（`docs/protocols.md` 8節）。
    /// 成功したら生成した at_uri（`at://did/app.bsky.feed.like/rkey`）を
    /// `reactions.at_uri` に自己保存する（`commit_repost` が `posts.atp_repost_rkey` を
    /// 自己保存するのと同じ流儀）。切替（別の絵文字への変更）の場合、旧 Like の削除は
    /// 呼び出し側が事前に `delete_atp_like` で行う（このメソッドは新規作成のみを担う）。
    pub async fn commit_like(
        &self,
        actor_id: i64,
        like: &LikeCommit<'_>,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        let LikeCommit {
            post_id,
            target_at_uri,
            target_at_cid,
            emoji,
            reaction_id,
        } = *like;
        let rkey = generate_tid();
        let created_at_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

        let (record_cbor, record_cid) = encode_bsky_feed_like(
            target_at_uri,
            target_at_cid,
            &created_at_str,
            emoji,
            reaction_id,
        )?;

        let record = CommitRecord {
            collection: "app.bsky.feed.like".to_string(),
            rkey: rkey.clone(),
            cbor: record_cbor,
            cid: record_cid,
            action: "create",
            blob_cids: vec![],
        };

        let result = self
            .commit_record_inner(actor_id, record, now, None)
            .await?;

        let at_uri_self = format!("at://{}/app.bsky.feed.like/{}", result.at_did, rkey);
        sqlx::query("UPDATE reactions SET at_uri = $1 WHERE post_id = $2 AND actor_id = $3")
            .bind(&at_uri_self)
            .bind(post_id)
            .bind(actor_id)
            .execute(&self.pool)
            .await?;

        tracing::info!(
            "[atp] like commit 完了: actor_id={}, rkey={}",
            actor_id,
            rkey
        );
        self.spawn_request_crawl();
        Ok(())
    }

    /// `app.bsky.graph.follow` レコードをコミットする。
    /// 成功時は生成した rkey を返す（将来のアンフォロー時に必要）。
    pub async fn commit_follow(
        &self,
        actor_id: i64,
        subject_did: &str,
        now: DateTime<Utc>,
    ) -> Result<String, AtpCommitError> {
        let rkey = generate_tid();
        let created_at_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

        let (record_cbor, record_cid) = encode_bsky_graph_follow(subject_did, &created_at_str)?;

        let record = CommitRecord {
            collection: "app.bsky.graph.follow".to_string(),
            rkey: rkey.clone(),
            cbor: record_cbor,
            cid: record_cid,
            action: "create",
            blob_cids: vec![],
        };

        self.commit_record_inner(actor_id, record, now, None)
            .await?;

        tracing::info!(
            "[atp] follow commit 完了: actor_id={}, subject={}, rkey={}",
            actor_id,
            subject_did,
            rkey
        );
        self.spawn_request_crawl();
        Ok(rkey)
    }

    /// `app.bsky.graph.block` レコードをコミットする（Bsky準拠ブロック機能）。
    /// 成功時は生成した rkey を返す（アンブロック時のレコード削除に必要）。
    pub async fn commit_block(
        &self,
        actor_id: i64,
        subject_did: &str,
        now: DateTime<Utc>,
    ) -> Result<String, AtpCommitError> {
        let rkey = generate_tid();
        let created_at_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

        let (record_cbor, record_cid) = encode_bsky_graph_block(subject_did, &created_at_str)?;

        let record = CommitRecord {
            collection: "app.bsky.graph.block".to_string(),
            rkey: rkey.clone(),
            cbor: record_cbor,
            cid: record_cid,
            action: "create",
            blob_cids: vec![],
        };

        self.commit_record_inner(actor_id, record, now, None)
            .await?;

        tracing::info!(
            "[atp] block commit 完了: actor_id={}, subject={}, rkey={}",
            actor_id,
            subject_did,
            rkey
        );
        self.spawn_request_crawl();
        Ok(rkey)
    }

    /// `app.bsky.graph.block` レコードを MST から削除する（アンブロック時）。
    pub async fn commit_delete_block(
        &self,
        actor_id: i64,
        rkey: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        self.delete_atp_record_generic(actor_id, "app.bsky.graph.block", rkey, now)
            .await
    }

    /// `app.bsky.graph.list` レコードをコミットする（リスト機能 #63、公開リストのみ呼ぶ）。
    /// 成功時は `(rkey, at_uri, cid)` を返す。呼び出し元が `ListRepository::set_atp_list_record`
    /// で `lists` テーブルに保存する。
    pub async fn commit_graph_list(
        &self,
        actor_id: i64,
        name: &str,
        now: DateTime<Utc>,
    ) -> Result<(String, String, String), AtpCommitError> {
        let rkey = generate_tid();
        let created_at_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

        let (record_cbor, record_cid) = encode_bsky_graph_list(name, &created_at_str)?;
        let cid_str = cid_to_string(&record_cid);

        let record = CommitRecord {
            collection: "app.bsky.graph.list".to_string(),
            rkey: rkey.clone(),
            cbor: record_cbor,
            cid: record_cid,
            action: "create",
            blob_cids: vec![],
        };

        let result = self
            .commit_record_inner(actor_id, record, now, None)
            .await?;
        let at_uri = format!("at://{}/app.bsky.graph.list/{}", result.at_did, rkey);

        tracing::info!(
            "[atp] list commit 完了: actor_id={}, rkey={}",
            actor_id,
            rkey
        );
        self.spawn_request_crawl();
        Ok((rkey, at_uri, cid_str))
    }

    /// `app.bsky.graph.listitem` レコードをコミットする（公開リストの、かつ Bsky 可視の
    /// メンバー追加時のみ呼ぶ）。成功時は `(rkey, at_uri)` を返す。
    pub async fn commit_graph_listitem(
        &self,
        actor_id: i64,
        list_uri: &str,
        subject_did: &str,
        now: DateTime<Utc>,
    ) -> Result<(String, String), AtpCommitError> {
        let rkey = generate_tid();
        let created_at_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

        let (record_cbor, record_cid) =
            encode_bsky_graph_listitem(list_uri, subject_did, &created_at_str)?;

        let record = CommitRecord {
            collection: "app.bsky.graph.listitem".to_string(),
            rkey: rkey.clone(),
            cbor: record_cbor,
            cid: record_cid,
            action: "create",
            blob_cids: vec![],
        };

        let result = self
            .commit_record_inner(actor_id, record, now, None)
            .await?;
        let at_uri = format!("at://{}/app.bsky.graph.listitem/{}", result.at_did, rkey);

        tracing::info!(
            "[atp] listitem commit 完了: actor_id={}, list={}, subject={}, rkey={}",
            actor_id,
            list_uri,
            subject_did,
            rkey
        );
        self.spawn_request_crawl();
        Ok((rkey, at_uri))
    }

    /// リポスト解除コミット（app.bsky.feed.repost レコードを MST から削除する）。
    pub async fn delete_atp_repost(
        &self,
        actor_id: i64,
        rkey: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        self.delete_atp_record_generic(actor_id, "app.bsky.feed.repost", rkey, now)
            .await
    }

    /// `app.bsky.feed.post` レコードを削除する。
    /// Fedi リモートポストのリポスト時に作るフォールバック投稿（`commit_post` が
    /// 本文「🔁」と元ポストURLのexternal embedをコミットし、
    /// `posts.at_rkey` に自己保存したもの）を、リポスト取り消し時に retract するために使う。
    pub async fn delete_atp_post(
        &self,
        actor_id: i64,
        rkey: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        self.delete_atp_record_generic(actor_id, "app.bsky.feed.post", rkey, now)
            .await
    }

    /// リアクション取消/切替コミット（`app.bsky.feed.like` レコードを MST から削除する）。
    /// `reactions.at_uri` のクリアは呼び出し側の責務
    /// （ローカル取消は行自体を DELETE するので不要。切替は直後の `commit_like` が上書きする）。
    pub async fn delete_atp_like(
        &self,
        actor_id: i64,
        rkey: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        self.delete_atp_record_generic(actor_id, "app.bsky.feed.like", rkey, now)
            .await
    }

    /// `app.bsky.graph.follow` レコードを削除コミットする（アンフォロー）。
    pub async fn commit_delete_follow(
        &self,
        actor_id: i64,
        rkey: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        self.delete_atp_record_generic(actor_id, "app.bsky.graph.follow", rkey, now)
            .await
    }

    /// 指定コレクションのレコードを MST から削除する。
    pub async fn delete_atp_record_generic(
        &self,
        actor_id: i64,
        collection: &str,
        rkey: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        let write = RepoWrite::Delete {
            collection: collection.to_string(),
            rkey: rkey.to_string(),
        };
        self.apply_write(
            actor_id,
            &write,
            now,
            PostLink::from(None),
            Announce::Firehose,
        )
        .await?;

        tracing::info!(
            "[atp] {} delete commit 完了: actor_id={}, rkey={}",
            collection,
            actor_id,
            rkey
        );
        self.spawn_request_crawl();
        Ok(())
    }

    /// `app.bsky.graph.list` レコードを削除する（リスト非公開化・削除時）。
    pub async fn delete_atp_graph_list(
        &self,
        actor_id: i64,
        rkey: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        self.delete_atp_record_generic(actor_id, "app.bsky.graph.list", rkey, now)
            .await
    }

    /// `app.bsky.graph.listitem` レコードを削除する（メンバー削除・リスト削除時）。
    pub async fn delete_atp_graph_listitem(
        &self,
        actor_id: i64,
        rkey: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        self.delete_atp_record_generic(actor_id, "app.bsky.graph.listitem", rkey, now)
            .await
    }

    /// プロフィール（再）コミット。新規登録時は avatar/description/pinned_post なしで呼ばれ、
    /// プロフィール編集時は bio・アバター blob 情報を渡して再コミットする。
    /// `pinned_post` はピン留め投稿への strongRef（uri, cid）。ピン留めが無い/ピン留め投稿が
    /// Bsky 側に存在しない場合は `None` を渡す（#61）。
    /// 既に `app.bsky.actor.profile/self` が存在するかで action(create/update)を自動判定する。
    pub async fn commit_profile(
        &self,
        actor_id: i64,
        profile: &ProfileCommit<'_>,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        let ProfileCommit {
            display_name,
            description,
            avatar_media,
            banner_media,
            pinned_post,
        } = profile;
        let existing: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM atp_records \
             WHERE actor_id = $1 AND collection = 'app.bsky.actor.profile' AND rkey = 'self')",
        )
        .bind(actor_id)
        .fetch_one(&self.pool)
        .await?;
        let action: &'static str = if existing { "update" } else { "create" };

        let created_at_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let avatar_ref = avatar_media
            .as_ref()
            .map(|(sha256, mime, size)| (sha256.as_str(), mime.as_str(), *size));
        let banner_ref = banner_media
            .as_ref()
            .map(|(sha256, mime, size)| (sha256.as_str(), mime.as_str(), *size));
        let pinned_post_ref = pinned_post
            .as_ref()
            .map(|(uri, cid)| (uri.as_str(), cid.as_str()));
        // bsky.app 等で付けた「ログアウトしたユーザーに表示しない」は actors に持っている。
        // ここで付け直さないと、seiran でプロフィールを編集するたびに外れる。
        let hide_from_unauthenticated = PgActorRepository::new(self.pool.clone())
            .find_hide_from_unauthenticated(actor_id)
            .await?;
        let self_labels: &[&str] = if hide_from_unauthenticated {
            &[crate::atp::self_settings::NO_UNAUTHENTICATED_LABEL]
        } else {
            &[]
        };
        let (record_cbor, record_cid) = encode_bsky_actor_profile(
            display_name,
            *description,
            avatar_ref,
            banner_ref,
            pinned_post_ref,
            self_labels,
            &created_at_str,
        )?;

        let record = CommitRecord {
            collection: "app.bsky.actor.profile".to_string(),
            rkey: "self".to_string(),
            cbor: record_cbor,
            cid: record_cid,
            action,
            blob_cids: vec![],
        };

        let result = self
            .commit_record_inner(actor_id, record, now, None)
            .await?;

        tracing::info!(
            "[atp] profile commit 完了（{}）: did={}",
            action,
            result.at_did
        );
        self.spawn_request_crawl();
        Ok(())
    }

    /// `chat.bsky.actor.declaration`（Bsky DM受信可否設定、rkey固定`self`）をコミットする。
    /// このレコードが無いと、Bluesky公式クライアントは相手（seiranユーザー）へのDM送信を
    /// 保守的にブロックする（`docs/protocols.md` 9節）。新規登録時・既存ユーザーへの
    /// バックフィルの両方から呼ばれる。既に同じ値で存在する場合も冪等に再コミットしてよい
    /// （呼び出し頻度は低いためコストは無視できる）。
    pub async fn commit_chat_declaration(
        &self,
        actor_id: i64,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        let existing: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM atp_records \
             WHERE actor_id = $1 AND collection = 'chat.bsky.actor.declaration' AND rkey = 'self')",
        )
        .bind(actor_id)
        .fetch_one(&self.pool)
        .await?;
        let action: &'static str = if existing { "update" } else { "create" };

        let (record_cbor, record_cid) = encode_chat_actor_declaration("all")?;

        let record = CommitRecord {
            collection: "chat.bsky.actor.declaration".to_string(),
            rkey: "self".to_string(),
            cbor: record_cbor,
            cid: record_cid,
            action,
            blob_cids: vec![],
        };

        let result = self
            .commit_record_inner(actor_id, record, now, None)
            .await?;

        tracing::info!(
            "[atp] chat declaration commit 完了（{}）: did={}",
            action,
            result.at_did
        );
        self.spawn_request_crawl();
        Ok(())
    }

    /// `org.seiran.actor.declaration`（リモートseiranアクターの相互申告マージ用、
    /// rkey固定`self`、#236）をコミットする。ローカルユーザー登録時（DID発行と同時）、
    /// および起動時のバックフィル（`commit_chat_declaration`と同様のパターン）から呼ぶ。
    pub async fn commit_seiran_actor_declaration(
        &self,
        actor_id: i64,
        ap_actor_uri: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        let existing: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM atp_records \
             WHERE actor_id = $1 AND collection = 'org.seiran.actor.declaration' AND rkey = 'self')",
        )
        .bind(actor_id)
        .fetch_one(&self.pool)
        .await?;
        let action: &'static str = if existing { "update" } else { "create" };

        let (record_cbor, record_cid) = encode_seiran_actor_declaration(ap_actor_uri)?;

        let record = CommitRecord {
            collection: "org.seiran.actor.declaration".to_string(),
            rkey: "self".to_string(),
            cbor: record_cbor,
            cid: record_cid,
            action,
            blob_cids: vec![],
        };

        let result = self
            .commit_record_inner(actor_id, record, now, None)
            .await?;

        tracing::info!(
            "[atp] seiran actor declaration commit 完了（{}）: did={}",
            action,
            result.at_did
        );
        self.spawn_request_crawl();
        Ok(())
    }

    /// `app.bsky.actor.contentVisibilityDeclaration`（Discoverフィード等のアルゴリズム
    /// レコメンドからの除外要求、rkey固定`self`）をコミットする。設定画面のプライバシー
    /// セクションからトグルするたびに呼ばれる（毎回 create/update を判定して冪等にコミット）。
    pub async fn commit_content_visibility(
        &self,
        actor_id: i64,
        hide_from_algorithmic_recommendations: bool,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        let (cbor, cid) =
            encode_content_visibility_declaration(hide_from_algorithmic_recommendations)?;
        self.commit_self_record(
            actor_id,
            "app.bsky.actor.contentVisibilityDeclaration",
            cbor,
            cid,
            now,
        )
        .await
    }

    /// `app.bsky.notification.declaration`（他のユーザーに投稿の通知を許可する範囲、
    /// rkey固定`self`）をコミットする。設定画面のプライバシーセクションから変えるたびに呼ばれる。
    pub async fn commit_notification_declaration(
        &self,
        actor_id: i64,
        allow_subscriptions: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        let (cbor, cid) = encode_notification_declaration(allow_subscriptions)?;
        self.commit_self_record(
            actor_id,
            "app.bsky.notification.declaration",
            cbor,
            cid,
            now,
        )
        .await
    }

    /// 通知の宣言（`app.bsky.notification.declaration/self`）と表示の宣言
    /// （`app.bsky.actor.contentVisibilityDeclaration/self`）のうち、リポジトリに無いものを
    /// `actors` の値からコミットする。actors に値がある以上、リポジトリにも同じ内容の
    /// レコードがあるようにする（レコードが無いと bsky.app 等は既定値を推測して表示するしかなく、
    /// リポジトリの書き出し・Relay への配信からも設定が読めない）。既にあるレコードは触らない。
    pub async fn ensure_self_setting_declarations(
        &self,
        actor_id: i64,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        use crate::atp::self_settings::{
            CONTENT_VISIBILITY_COLLECTION, NOTIFICATION_DECLARATION_COLLECTION,
        };
        use crate::repository::atp::record_cid;
        let actors = PgActorRepository::new(self.pool.clone());
        if record_cid(
            &self.pool,
            actor_id,
            NOTIFICATION_DECLARATION_COLLECTION,
            "self",
        )
        .await?
        .is_none()
        {
            let allow = actors.find_allow_activity_subscriptions(actor_id).await?;
            self.commit_notification_declaration(actor_id, &allow, now)
                .await?;
        }
        if record_cid(&self.pool, actor_id, CONTENT_VISIBILITY_COLLECTION, "self")
            .await?
            .is_none()
        {
            let hide = actors
                .find_hide_from_algorithmic_recommendations(actor_id)
                .await?;
            self.commit_content_visibility(actor_id, hide, now).await?;
        }
        Ok(())
    }

    /// rkey `self` の単一レコードを、`atp_records` の有無で create/update を決めてコミットする。
    async fn commit_self_record(
        &self,
        actor_id: i64,
        collection: &str,
        cbor: Vec<u8>,
        cid: Cid,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        let existing: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM atp_records \
             WHERE actor_id = $1 AND collection = $2 AND rkey = 'self')",
        )
        .bind(actor_id)
        .bind(collection)
        .fetch_one(&self.pool)
        .await?;
        let action: &'static str = if existing { "update" } else { "create" };

        let record = CommitRecord {
            collection: collection.to_string(),
            rkey: "self".to_string(),
            cbor,
            cid,
            action,
            blob_cids: vec![],
        };

        let result = self
            .commit_record_inner(actor_id, record, now, None)
            .await?;

        tracing::info!(
            "[atp] {}/self commit 完了（{}）: did={}",
            collection,
            action,
            result.at_did
        );
        self.spawn_request_crawl();
        Ok(())
    }

    /// #identity イベントを DB に保存して subscribeRepos にブロードキャストする。
    /// ユーザー登録完了後に呼び出し、Relay/AppView に handle の再検証を促す。
    pub async fn broadcast_identity_event(
        &self,
        actor_id: i64,
        did: &str,
        handle: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        let time_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

        // まず seq を確保するために frame_bytes なしで INSERT する。
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO atp_repo_events (event_type, actor_id, did, handle)
             VALUES ('identity', $1, $2, $3)
             RETURNING id",
        )
        .bind(actor_id)
        .bind(did)
        .bind(handle)
        .fetch_one(&self.pool)
        .await?;

        // 実 seq でフレームを生成し、圧縮して DB に保存してからブロードキャスト。
        let frame = build_identity_frame(seq, did, handle, &time_str)?;
        let compressed =
            zstd::encode_all(&frame[..], 3).map_err(|e| RepoError::Cbor(e.to_string()))?;
        sqlx::query("UPDATE atp_repo_events SET frame_bytes = $1 WHERE id = $2")
            .bind(&compressed)
            .bind(seq)
            .execute(&self.pool)
            .await?;

        self.publish_event(AtpCommitEvent {
            frame_bytes: frame,
            seq,
        });

        tracing::info!(
            "[atp] identity broadcast: did={}, handle={}, seq={}",
            did,
            handle,
            seq
        );
        Ok(())
    }

    /// #account イベントを DB に保存して subscribeRepos にブロードキャストする。
    /// `active=false, status="deleted"` でアカウント削除を AppView/Relay に通知する（退会機能 #29）。
    pub async fn broadcast_account_event(
        &self,
        actor_id: i64,
        did: &str,
        handle: &str,
        now: DateTime<Utc>,
        active: bool,
        status: Option<&str>,
    ) -> Result<(), AtpCommitError> {
        let time_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO atp_repo_events (event_type, actor_id, did, handle)
             VALUES ('account', $1, $2, $3)
             RETURNING id",
        )
        .bind(actor_id)
        .bind(did)
        .bind(handle)
        .fetch_one(&self.pool)
        .await?;

        let frame = build_account_frame(seq, did, handle, &time_str, active, status)?;
        let compressed =
            zstd::encode_all(&frame[..], 3).map_err(|e| RepoError::Cbor(e.to_string()))?;
        sqlx::query("UPDATE atp_repo_events SET frame_bytes = $1 WHERE id = $2")
            .bind(&compressed)
            .bind(seq)
            .execute(&self.pool)
            .await?;

        self.publish_event(AtpCommitEvent {
            frame_bytes: frame,
            seq,
        });

        tracing::info!(
            "[atp] account broadcast: did={}, active={}, seq={}",
            did,
            active,
            seq
        );
        Ok(())
    }

    /// DID 転入でレコードを取り込み終えたアカウントを有効にする。`#account`/`#identity`/`#sync`
    /// を流し（`broadcast_account_activation`）、有効化前に積んでいた書き込みを順に通常の
    /// コミットとして流してから、積むのをやめる（`actors.atp_activation_pending`）。
    /// 途中で失敗してもやり直せる（イベントの送り直しは害が無く、積んだ書き込みは流すたびに
    /// 消すので二度流さない）。
    pub async fn activate_migrated_account(
        &self,
        actor_id: i64,
        handle: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        self.broadcast_account_activation(actor_id, handle, now)
            .await?;
        let mut drained = 0usize;
        let mut attempt = 1;
        loop {
            let next = sqlx::query(
                "SELECT id, collection, rkey, action, record_cbor, blob_cids, post_id
                 FROM atp_deferred_writes WHERE actor_id = $1 ORDER BY id LIMIT 1",
            )
            .bind(actor_id)
            .fetch_optional(&self.pool)
            .await?;
            let Some(row) = next else {
                match self.finish_activation(actor_id).await {
                    Ok(true) => break,
                    // 確かめている間に新しく積まれた。続けて流す。
                    Ok(false) => continue,
                    Err(AtpCommitError::Db(e))
                        if crate::db::is_serialization_failure(&e)
                            && attempt < MAX_SERIALIZATION_RETRIES =>
                    {
                        attempt += 1;
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            };
            let deferred_id: i64 = row.try_get("id")?;
            let collection: String = row.try_get("collection")?;
            let rkey: String = row.try_get("rkey")?;
            let action: String = row.try_get("action")?;
            let post_id: Option<i64> = row.try_get("post_id")?;
            let write = match row.try_get::<Option<Vec<u8>>, _>("record_cbor")? {
                Some(cbor) => {
                    let blob_cids: Vec<String> = row.try_get("blob_cids")?;
                    RepoWrite::Put(CommitRecord {
                        collection,
                        rkey,
                        cid: cid_from_dagcbor(&cbor),
                        cbor,
                        action: if action == "update" {
                            "update"
                        } else {
                            "create"
                        },
                        blob_cids: blob_cids
                            .iter()
                            .filter_map(|c| cid_from_str(c).ok())
                            .collect(),
                    })
                }
                None => RepoWrite::Delete { collection, rkey },
            };
            self.apply_write(
                actor_id,
                &write,
                now,
                PostLink::from(post_id),
                Announce::Drain(deferred_id),
            )
            .await?;
            drained += 1;
        }
        self.spawn_request_crawl();
        tracing::info!(
            "[atp] 転入アカウントを有効化しました: actor_id={}, 積んでいた書き込み {} 件を流しました",
            actor_id,
            drained
        );
        Ok(())
    }

    /// 積んだ書き込みが残っていなければ、積むのをやめる。残っていれば false。書き込みの積み込み
    /// （`try_apply_write`）と同じく SERIALIZABLE で行い、確かめてから止めるまでの間に
    /// 積まれた書き込みが取り残されないようにする（競合すればどちらかが直列化失敗になる）。
    async fn finish_activation(&self, actor_id: i64) -> Result<bool, AtpCommitError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
            .execute(&mut *tx)
            .await?;
        let remaining: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM atp_deferred_writes WHERE actor_id = $1)",
        )
        .bind(actor_id)
        .fetch_one(&mut *tx)
        .await?;
        if remaining {
            return Ok(false);
        }
        sqlx::query("UPDATE actors SET atp_activation_pending = FALSE WHERE id = $1")
            .bind(actor_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// DID 転入でリポジトリを取り込み終えたアカウントを、Relay/AppView に有効なアカウントとして
    /// 知らせる。公式 PDS の `activateAccount` と同じく `#account`（active）→`#identity`→`#sync`
    /// を1トランザクションで記録してから流す。取り込んだレコードは `#commit` で流していない
    /// （`Announce::Silent`）ので、`#sync` がリポジトリの最新の commit を伝え、Relay はこれを
    /// 起点に以後の `#commit` を検証する。
    async fn broadcast_account_activation(
        &self,
        actor_id: i64,
        handle: &str,
        now: DateTime<Utc>,
    ) -> Result<(), AtpCommitError> {
        let time_str = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut tx = self.pool.begin().await?;

        let row = sqlx::query(
            "SELECT a.at_did, a.at_repo_cid, a.at_repo_rev, b.bytes AS commit_bytes
             FROM actors a
             LEFT JOIN atp_blocks b ON b.actor_id = a.id AND b.cid = a.at_repo_cid
             WHERE a.id = $1",
        )
        .bind(actor_id)
        .fetch_one(&mut *tx)
        .await?;
        let did: String = row
            .try_get::<Option<String>, _>("at_did")?
            .ok_or(AtpCommitError::ActorConfig("at_did が未設定"))?;
        // 取り込むレコードが1件も無かった（リポジトリが空の）ときは、知らせる commit が無いので
        // `#sync` は出さない。
        let sync = match (
            row.try_get::<Option<String>, _>("at_repo_cid")?,
            row.try_get::<Option<String>, _>("at_repo_rev")?,
            row.try_get::<Option<Vec<u8>>, _>("commit_bytes")?,
        ) {
            (Some(cid_str), Some(rev), Some(bytes)) => {
                let commit_cid = cid_from_str(&cid_str)?;
                let car = encode_car(&commit_cid, &[(commit_cid, bytes)])?;
                Some((cid_str, rev, car))
            }
            _ => None,
        };
        let event_types: &[&str] = if sync.is_some() {
            &["account", "identity", "sync"]
        } else {
            &["account", "identity"]
        };

        let mut frames: Vec<(i64, Vec<u8>)> = Vec::with_capacity(event_types.len());
        for &event_type in event_types {
            let sync_cols = sync
                .as_ref()
                .filter(|_| event_type == "sync")
                .map(|(cid, rev, _)| (cid.as_str(), rev.as_str()));
            let seq: i64 = sqlx::query_scalar(
                "INSERT INTO atp_repo_events (event_type, actor_id, did, handle, commit_cid, rev)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 RETURNING id",
            )
            .bind(event_type)
            .bind(actor_id)
            .bind(&did)
            .bind(handle)
            .bind(sync_cols.map(|(cid, _)| cid))
            .bind(sync_cols.map(|(_, rev)| rev))
            .fetch_one(&mut *tx)
            .await?;
            let frame = match (event_type, &sync) {
                ("account", _) => build_account_frame(seq, &did, handle, &time_str, true, None)?,
                ("identity", _) => build_identity_frame(seq, &did, handle, &time_str)?,
                (_, Some((_, rev, car))) => build_sync_frame(seq, &did, rev, car, &time_str)?,
                _ => unreachable!("sync が無ければ #sync を積まない"),
            };
            let compressed =
                zstd::encode_all(&frame[..], 3).map_err(|e| RepoError::Cbor(e.to_string()))?;
            sqlx::query("UPDATE atp_repo_events SET frame_bytes = $1 WHERE id = $2")
                .bind(&compressed)
                .bind(seq)
                .execute(&mut *tx)
                .await?;
            frames.push((seq, frame));
        }
        tx.commit().await?;

        for (seq, frame_bytes) in frames {
            self.publish_event(AtpCommitEvent { frame_bytes, seq });
        }
        tracing::info!(
            "[atp] account activation broadcast: did={}, rev={:?}",
            did,
            sync.as_ref().map(|(_, rev, _)| rev)
        );
        Ok(())
    }
}
