//! AT Protocol AppView クライアント & PDS コミットモジュール
//!
//! - 公開 AppView (`api.bsky.app`) から過去ログを取得する（認証不要）
//! - PDS への createSession + createRecord でポストを送信する（要 App Password）

use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::traits::JobQueue;

/// Bsky AppView のベース URL。未設定時は本番の公開AppView。
/// E2E テストではローカルのスタブサーバーに向けるために使う。
pub fn appview_base_url() -> String {
    std::env::var("ATP_APPVIEW_URL")
        .unwrap_or_else(|_| "https://api.bsky.app".to_string())
        .trim_end_matches('/')
        .to_string()
}

// ─── 型定義 ────────────────────────────────────────────────────────────────

/// AppView の PostView から取り出した投稿。本文・embed・facets・`seiranPost` 等は
/// `record`（`app.bsky.feed.post` の生 JSON）のまま持ち、保存時に Jetstream と同じ
/// `crate::atp::ingest` が解釈する（取得経路ごとに解釈を書かない）。
#[derive(Debug, Clone)]
pub struct BskyPost {
    /// `at://did:plc:.../app.bsky.feed.post/{rkey}`
    pub uri: String,
    pub cid: String,
    pub author_did: String,
    pub author_handle: String,
    pub author_display_name: Option<String>,
    pub author_avatar: Option<String>,
    pub indexed_at: DateTime<Utc>,
    /// AppView が編集を採用した日時（編集されていなければ `None`）。
    pub edited_at: Option<DateTime<Utc>>,
    /// `app.bsky.feed.post` レコード本体。
    pub record: serde_json::Value,
    /// `record.seiranPost.counterpartAuthorId`（他 seiran の投稿者が AP 側の相手として申告する
    /// Actor URI）。投稿者の保存で宣言レコードの代わりに使う（`DeclarationLookup::Known`）。
    pub seiran_counterpart_author: Option<String>,
    /// AppView の PostView に付いてきた threadgate の `allow`（threadgate が無い、または
    /// PostView から読み取っていなければ `None`）。`upsert_bsky_post_deferring_gates` が
    /// 後追いのジョブを待たずに返信制限を保存するのに使う。
    pub threadgate_allow: Option<serde_json::Value>,
}

impl BskyPost {
    /// AppView の PostView（`getPosts`・`searchPosts` の `posts[]` の要素）から組み立てる。
    fn from_post_view(p: &serde_json::Value) -> Option<Self> {
        let record = p.get("record")?;
        let created_at = record
            .get("createdAt")
            .and_then(|v| v.as_str())
            .and_then(|value| value.parse::<DateTime<Utc>>().ok());
        let indexed_at = p
            .get("indexedAt")
            .and_then(|v| v.as_str())
            .and_then(|value| value.parse::<DateTime<Utc>>().ok())
            .or(created_at)
            .unwrap_or_else(Utc::now);
        Some(Self {
            uri: p["uri"].as_str()?.to_string(),
            cid: p["cid"].as_str()?.to_string(),
            author_did: p["author"]["did"].as_str()?.to_string(),
            author_handle: p["author"]["handle"].as_str()?.to_string(),
            author_display_name: p["author"]["displayName"].as_str().map(str::to_string),
            author_avatar: p["author"]["avatar"].as_str().map(str::to_string),
            indexed_at,
            edited_at: p
                .get("editedAt")
                .and_then(|v| v.as_str())
                .and_then(|value| value.parse().ok()),
            record: record.clone(),
            seiran_counterpart_author: seiran_counterpart_author_of(record),
            threadgate_allow: threadgate_allow_of_post_view(p),
        })
    }
}

/// PostView の `threadgate.record.allow`（`BskyPost::threadgate_allow`）。threadgate があって
/// `allow` が無ければ「誰も返信不可」の `[]`（`fetch_bsky_gates` と同じ正規化）。
fn threadgate_allow_of_post_view(post_view: &serde_json::Value) -> Option<serde_json::Value> {
    let record = post_view.get("threadgate")?.get("record")?;
    Some(
        record
            .get("allow")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([])),
    )
}

/// `record.seiranPost.counterpartAuthorId` が `https://` の URI ならそれ（AP の Actor URI。
/// AT DID 等は AP 側の相手の申告にならない）。
fn seiran_counterpart_author_of(record: &serde_json::Value) -> Option<String> {
    crate::seiran_post::SeiranPost::extract(record)
        .map(|sp| sp.counterpart_author_id)
        .filter(|id| id.starts_with("https://"))
}

#[derive(Debug, Clone)]
pub struct AtpSession {
    pub did: String,
    pub handle: String,
    pub access_jwt: String,
    pub refresh_jwt: String,
}

// ─── AppView レスポンス内部型 ──────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct GetAuthorFeedResp {
    feed: Vec<FeedViewPost>,
    cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FeedViewPost {
    post: PostView,
    /// リポストの場合 `$type` が入る。通常投稿は null。
    reason: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PostView {
    uri: String,
    cid: String,
    author: ProfileViewBasic,
    record: serde_json::Value,
    indexed_at: String,
    #[serde(default)]
    edited_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProfileViewBasic {
    did: String,
    handle: String,
    #[serde(default)]
    display_name: Option<String>,
    #[serde(default)]
    avatar: Option<String>,
}

// ─── PDS セッション/レスポンス内部型 ──────────────────────────────────────

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSessionResp {
    did: String,
    handle: String,
    access_jwt: String,
    refresh_jwt: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CreateRecordReq<'a> {
    repo: &'a str,
    collection: &'a str,
    record: serde_json::Value,
}

#[derive(Debug, Deserialize)]
struct CreateRecordResp {
    uri: String,
    cid: String,
}

use crate::atp::ingest::{
    apply_bsky_edit, parse_post_record, prepare_bsky_post, queue_seiran_edit_fetch, save_bsky_post,
    BskyIngestOutcome, BskyPostAuthor, GateFetch, IncomingBskyPost, IngestMode,
};
use crate::repository::post_edit::PostEditOutcome;

// ─── 公開 API ─────────────────────────────────────────────────────────────

/// Bluesky AppView から過去ログを最大 `max_posts` 件 / `max_days` 日分取得する。
///
/// 公開エンドポイントを使用するため認証不要。
/// `did` は `did:plc:...` 形式のほかハンドル (`user.bsky.social`) も受け付ける。
pub async fn fetch_atp_history(
    client: &reqwest::Client,
    did: &str,
    max_posts: usize,
    max_days: i64,
) -> Result<Vec<BskyPost>, String> {
    let cutoff = Utc::now() - Duration::days(max_days);
    let mut posts: Vec<BskyPost> = Vec::new();
    let mut cursor: Option<String> = None;

    loop {
        if posts.len() >= max_posts {
            break;
        }

        let mut url = format!(
            "{}/xrpc/app.bsky.feed.getAuthorFeed?actor={}&limit=100",
            appview_base_url(),
            urlencoding::encode(did)
        );
        if let Some(ref c) = cursor {
            url.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }

        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| format!("getAuthorFeed HTTP エラー: {}", e))?;

        if !resp.status().is_success() {
            return Err(format!(
                "getAuthorFeed 失敗 ({}): did={}",
                resp.status(),
                did
            ));
        }

        let body: GetAuthorFeedResp = resp
            .json()
            .await
            .map_err(|e| format!("getAuthorFeed パースエラー: {}", e))?;

        let next_cursor = body.cursor.clone();
        let mut reached_cutoff = false;

        for item in body.feed {
            // リポストは除外
            if item.reason.is_some() {
                continue;
            }

            let post = item.post;
            let record = &post.record;

            // `app.bsky.feed.post` のみ対象
            if record.get("$type").and_then(|v| v.as_str()) != Some("app.bsky.feed.post") {
                continue;
            }

            let created_at = record
                .get("createdAt")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<DateTime<Utc>>().ok())
                .unwrap_or_else(Utc::now);

            if created_at < cutoff {
                reached_cutoff = true;
                break;
            }

            let indexed_at = post
                .indexed_at
                .parse::<DateTime<Utc>>()
                .unwrap_or_else(|_| Utc::now());

            posts.push(BskyPost {
                uri: post.uri,
                cid: post.cid,
                author_did: post.author.did,
                author_handle: post.author.handle,
                author_display_name: post.author.display_name,
                author_avatar: post.author.avatar,
                indexed_at,
                edited_at: post.edited_at.and_then(|s| s.parse().ok()),
                seiran_counterpart_author: seiran_counterpart_author_of(&post.record),
                record: post.record,
                threadgate_allow: None,
            });

            if posts.len() >= max_posts {
                break;
            }
        }

        if reached_cutoff || next_cursor.is_none() || posts.len() >= max_posts {
            break;
        }
        cursor = next_cursor;
    }

    Ok(posts)
}

/// AppView `app.bsky.feed.getPosts` で AT URI を指定して単一ポストを取得する。
///
/// firehose から通知された AT URI を正確に取得するための用途。
pub async fn fetch_single_bsky_post(
    client: &reqwest::Client,
    at_uri: &str,
) -> Result<Option<BskyPost>, String> {
    let url = format!(
        "{}/xrpc/app.bsky.feed.getPosts?uris={}",
        appview_base_url(),
        urlencoding::encode(at_uri)
    );

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("getPosts HTTP エラー: {}", e))?;

    if !resp.status().is_success() {
        return Ok(None);
    }

    let json: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| format!("getPosts パースエラー: {}", e))?;

    let posts = match json["posts"].as_array() {
        Some(a) if !a.is_empty() => a,
        _ => return Ok(None),
    };

    Ok(BskyPost::from_post_view(&posts[0]))
}

/// `com.atproto.repo.getRecord` で任意コレクションのレコード`value`だけを取得する
/// （AppView経由、`api.bsky.app`は主要`com.atproto.*`読み取りメソッドの透過プロキシとして
/// 動作する）。レコード不在（404）・取得失敗時は`None`（呼び出し側は「制限なし」として扱う）。
pub async fn get_record_value(
    client: &reqwest::Client,
    repo: &str,
    collection: &str,
    rkey: &str,
) -> Option<serde_json::Value> {
    let url = format!(
        "{}/xrpc/com.atproto.repo.getRecord?repo={}&collection={}&rkey={}",
        appview_base_url(),
        urlencoding::encode(repo),
        urlencoding::encode(collection),
        urlencoding::encode(rkey),
    );
    let resp = client.get(&url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: serde_json::Value = resp.json().await.ok()?;
    json.get("value").cloned()
}

/// Bsky投稿の `at://` URI から末尾の rkey を取り出す。
fn rkey_from_at_uri(at_uri: &str) -> Option<&str> {
    at_uri.rsplit('/').next().filter(|s| !s.is_empty())
}

/// リモートDIDが自己申告する`org.seiran.actor.declaration`（rkey固定`self`）の
/// `apActorUri`を取得する（#236、リモートseiranアクターの相互申告マージ用）。
/// レコード不在・取得失敗時は`None`（このDIDはseiranアクターではない、またはまだ
/// 宣言していない、として扱う）。
///
/// **`get_record_value`（公開AppView経由）は使わない。** 公開AppView
/// （`api.bsky.app`）の`com.atproto.repo.getRecord`は`app.bsky.*`等の既知lexiconしか
/// 中継せず、`org.seiran.actor.declaration`のような独自NSIDは実在するレコードでも
/// 常に`RecordNotFound`を返す。DIDを`atproto_pds`サービスへ
/// 解決し、そのPDSへ直接`getRecord`する必要がある。
pub async fn fetch_seiran_actor_declaration(did: &str) -> Option<String> {
    let resolved = super::did_resolve::resolve_service_endpoint(did, "atproto_pds")
        .await
        .ok()?;
    let target_url = format!(
        "{}/xrpc/com.atproto.repo.getRecord?repo={}&collection=org.seiran.actor.declaration&rkey=self",
        resolved.url,
        urlencoding::encode(did),
    );
    // [SEC-3] `resolve_service_endpoint`が検証したIPへ接続を固定する
    // （`handlers/xrpc/proxy.rs`と同じ理由。再解決するとDNS rebindingの余地が残る）。
    let target_host = reqwest::Url::parse(&target_url)
        .ok()?
        .host_str()
        .map(str::to_string)?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(10))
        .resolve_to_addrs(&target_host, &resolved.addresses)
        .build()
        .ok()?;
    let resp = client.get(&target_url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let json: serde_json::Value = resp.json().await.ok()?;
    json.get("value")
        .and_then(|v| v.get("apActorUri"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

/// Bsky投稿のthreadgate（返信許可ルール）・postgate（引用可否）を取得する。
///
/// 両方とも投稿と同じ`rkey`を持つ（AT Protocol標準の規約）ため、投稿の`at_uri`から
/// 直接rkeyを取り出して個別に`getRecord`する。
///
/// 戻り値:
/// - `reply_allow`: `None`=制限なし（threadgateレコード無し）。`Some(値)`はthreadgateレコードの
///   `allow`フィールドそのもの（未指定なら空配列として正規化、`[]`は「誰も返信不可」を意味する）。
///   評価（メンション/フォロー/リスト判定）は表示側（`seiran-api`）が`posts.mention_facets`・
///   `follows`・`lists`テーブルを使って行う（ここでは生ルールの取得のみ）。
/// - `quote_disabled`: postgateの`embeddingRules`に`#disableRule`が含まれるか
///   （postgateは仕様上「全員可」「全員不可」の二値のみで部分許可は無い）。
pub async fn fetch_bsky_gates(
    client: &reqwest::Client,
    author_did: &str,
    post_at_uri: &str,
) -> (Option<serde_json::Value>, bool) {
    let Some(rkey) = rkey_from_at_uri(post_at_uri) else {
        return (None, false);
    };

    let (threadgate, postgate) = tokio::join!(
        get_record_value(client, author_did, "app.bsky.feed.threadgate", rkey),
        get_record_value(client, author_did, "app.bsky.feed.postgate", rkey),
    );

    let reply_allow = threadgate.map(|v| {
        v.get("allow")
            .cloned()
            .unwrap_or_else(|| serde_json::json!([]))
    });

    let quote_disabled = postgate
        .and_then(|v| v.get("embeddingRules").and_then(|r| r.as_array().cloned()))
        .map(|rules| {
            rules.iter().any(|r| {
                r.get("$type").and_then(|t| t.as_str())
                    == Some("app.bsky.feed.postgate#disableRule")
            })
        })
        .unwrap_or(false);

    (reply_allow, quote_disabled)
}

/// `app.bsky.graph.getList` でリストの全メンバーDIDを取得する（ページング込み）。
/// threadgate の listRule 評価用（`bsky_remote_list_membership_cache`、
/// `Job::BskyListMembershipResolve`）。取得失敗時はこれまでに集められた分のみ返す。
pub async fn fetch_bsky_list_members(client: &reqwest::Client, list_uri: &str) -> Vec<String> {
    let mut dids = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut url = format!(
            "{}/xrpc/app.bsky.graph.getList?list={}&limit=100",
            appview_base_url(),
            urlencoding::encode(list_uri)
        );
        if let Some(c) = &cursor {
            url.push_str(&format!("&cursor={}", urlencoding::encode(c)));
        }

        let resp = match client.get(&url).send().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(
                    "[fetch_bsky_list_members] HTTPエラー list={}: {}",
                    list_uri,
                    e
                );
                break;
            }
        };
        if !resp.status().is_success() {
            break;
        }
        let json: serde_json::Value = match resp.json().await {
            Ok(j) => j,
            Err(_) => break,
        };
        let Some(items) = json["items"].as_array() else {
            break;
        };
        for item in items {
            if let Some(did) = item["subject"]["did"].as_str() {
                dids.push(did.to_string());
            }
        }

        cursor = json["cursor"].as_str().map(str::to_string);
        if cursor.is_none() || items.is_empty() {
            break;
        }
        // 想定外の巨大リストで無限ループ・過剰リクエストにならないよう上限を設ける。
        if dids.len() >= 5000 {
            break;
        }
    }
    dids
}

/// `app.bsky.actor.profile` の `pinnedPost`（`com.atproto.repo.strongRef`）。
#[derive(Debug, Clone, Deserialize)]
pub struct BskyPinnedPostRef {
    pub uri: String,
    pub cid: String,
}

/// `app.bsky.actor.getProfile` レスポンスから必要なフィールドのみ取り出したもの。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BskyProfile {
    pub did: String,
    pub handle: String,
    pub display_name: Option<String>,
    pub description: Option<String>,
    pub avatar: Option<String>,
    /// 背景画像（バナー）。`getProfile`（`ProfileViewDetailed`）のみが返すフィールドで、
    /// フォロワー一覧等の`ProfileViewBasic`/`ProfileView`には含まれない。
    #[serde(default)]
    pub banner: Option<String>,
    /// ピン留め投稿（#61）。Bsky はピン留めを1件までしかサポートしない。
    #[serde(default)]
    pub pinned_post: Option<BskyPinnedPostRef>,
}

/// Bsky ポストを `posts` テーブルへ反映し、ローカル post_id を返す（既存なら既存の id、
/// 無ければ新規挿入）。Jetstream と同じ取り込み処理（`crate::atp::ingest`）を通すので、
/// `seiranPost`・facets・絵文字・返信/引用の解決も同じになる。
/// ピン留め（`pinnedPost`）・過去ログ同期・ブリッジ元の取得で使う。
pub async fn upsert_bsky_post(
    pool: &sqlx::PgPool,
    queue: &Arc<dyn JobQueue>,
    http: &reqwest::Client,
    actor_id: i64,
    post: &BskyPost,
) -> Result<i64, String> {
    ingest_appview_post(pool, queue, http, actor_id, post, &GateFetch::Inline).await
}

/// `upsert_bsky_post` と同じだが、返信許可・引用可否の取得（投稿1件ごとに `getRecord` 2回）を
/// 待たずに `Job::BskyGatesFetch` へ回す。検索結果のように多数の投稿をまとめて取り込み、
/// その応答を利用者が待っている場合に使う。PostView に threadgate が付いていれば返信制限は
/// その場で保存する（引用可否はジョブが取るまで「制限なし」）。
pub async fn upsert_bsky_post_deferring_gates(
    pool: &sqlx::PgPool,
    queue: &Arc<dyn JobQueue>,
    http: &reqwest::Client,
    actor_id: i64,
    post: &BskyPost,
) -> Result<i64, String> {
    let gate_fetch = GateFetch::Deferred {
        threadgate_allow: post.threadgate_allow.clone(),
    };
    ingest_appview_post(pool, queue, http, actor_id, post, &gate_fetch).await
}

async fn ingest_appview_post(
    pool: &sqlx::PgPool,
    queue: &Arc<dyn JobQueue>,
    http: &reqwest::Client,
    actor_id: i64,
    post: &BskyPost,
    gate_fetch: &GateFetch,
) -> Result<i64, String> {
    let incoming = prepare_appview_post(pool, actor_id, post).await?;
    let outcome = save_bsky_post(pool, queue, http, &incoming, gate_fetch)
        .await
        .map_err(|e| e.to_string())?;
    // 保存済みの投稿が、こちらの知らないうちに編集されていた（接続が切れていた間の編集や、
    // フォローしていない人の投稿）。
    if let BskyIngestOutcome::Duplicate { post_id } = &outcome {
        if incoming.edited_at.is_some() {
            let edit = apply_bsky_edit(pool, *post_id, &incoming)
                .await
                .map_err(|e| e.to_string())?;
            if edit == PostEditOutcome::CidAdvanced {
                queue_seiran_edit_fetch(queue, &post.uri).await?;
            }
        }
    }
    Ok(outcome.post_id())
}

/// AppView から取得した投稿を、保存・編集の反映に使う形にする。
pub(crate) async fn prepare_appview_post(
    pool: &sqlx::PgPool,
    actor_id: i64,
    post: &BskyPost,
) -> Result<IncomingBskyPost, String> {
    let mut parsed = parse_post_record(&post.author_did, &post.record, post.cid.clone())
        .ok_or_else(|| format!("投稿レコードに text/createdAt がありません: {}", post.uri))?;
    parsed.edited_at = post.edited_at;
    let author = BskyPostAuthor {
        actor_id,
        username: post.author_handle.clone(),
        display_name: post.author_display_name.clone(),
        avatar_url: post.author_avatar.clone(),
    };
    // こちらから取りに行ったものなので、拒否サーバーの制限は掛けない（`IngestMode::Fetched`）。
    prepare_bsky_post(
        pool,
        &post.author_did,
        &post.uri,
        parsed,
        author,
        IngestMode::Fetched,
    )
    .await
    .ok_or_else(|| format!("投稿を準備できませんでした: {}", post.uri))
}

/// AppView `app.bsky.actor.getProfile` でプロフィールを取得する。
///
/// `actor` はハンドル（`alice.bsky.social`）または DID（`did:plc:...`）。
/// フォロー処理（アクター登録）とプロフィール表示の両方から使う共通のエントリポイント。
pub async fn fetch_bsky_profile(
    client: &reqwest::Client,
    actor: &str,
) -> Result<BskyProfile, String> {
    let url = format!(
        "{}/xrpc/app.bsky.actor.getProfile?actor={}",
        appview_base_url(),
        urlencoding::encode(actor)
    );

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("getProfile HTTP エラー: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!(
            "getProfile 失敗 ({}): actor={}",
            resp.status(),
            actor
        ));
    }

    resp.json::<BskyProfile>()
        .await
        .map_err(|e| format!("getProfile パースエラー: {}", e))
}

/// `app.bsky.graph.getFollowers` レスポンスの `followers` 配列の1要素。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BskyFollowerProfile {
    pub did: String,
    pub handle: String,
    pub display_name: Option<String>,
    pub avatar: Option<String>,
}

/// AppView `app.bsky.graph.getFollowers` でフォロワー一覧をページングして取得する。
///
/// 認証不要の公開エンドポイント。`bsky_follower_poll` がローカルユーザーごとに定期ポーリング
/// する用途（Jetstream の `wantedDids` はフォロー元を事前検知できないため、この方式で
/// リモート Bsky アクターからのフォローを検知する）。
/// 戻り値: (フォロワー一覧, 次ページカーソル)。
pub async fn fetch_bsky_followers(
    client: &reqwest::Client,
    actor_did: &str,
    cursor: Option<&str>,
    limit: u32,
) -> Result<(Vec<BskyFollowerProfile>, Option<String>), String> {
    let mut url = format!(
        "{}/xrpc/app.bsky.graph.getFollowers?actor={}&limit={}",
        appview_base_url(),
        urlencoding::encode(actor_did),
        limit
    );
    if let Some(c) = cursor {
        url.push_str(&format!("&cursor={}", urlencoding::encode(c)));
    }

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("getFollowers HTTP エラー: {}", e))?;

    if !resp.status().is_success() {
        return Err(format!(
            "getFollowers 失敗 ({}): actor={}",
            resp.status(),
            actor_did
        ));
    }

    #[derive(Debug, Deserialize)]
    struct GetFollowersResp {
        followers: Vec<BskyFollowerProfile>,
        cursor: Option<String>,
    }

    let body: GetFollowersResp = resp
        .json()
        .await
        .map_err(|e| format!("getFollowers パースエラー: {}", e))?;

    Ok((body.followers, body.cursor))
}

/// AppView `app.bsky.feed.searchPosts` でポストを全文検索する。
///
/// 戻り値: (post viewの正規化結果, 次ページカーソル)。`limit`と`until`はAppViewへ
/// そのまま渡す。エラー時は空リストを返す（呼び出し元はローカル DB 検索結果のみへ
/// フォールバックする設計のため、エラーを致命扱いしない）。
/// `app.bsky.feed.searchPosts` に渡す絞り込み（検索語以外）。
#[derive(Debug, Clone, Default)]
pub struct AppViewSearchOptions {
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    /// 投稿者の DID。
    pub author: Option<String>,
    /// ハッシュタグ（先頭 `#` なし）。
    pub tag: Option<String>,
}

pub async fn search_appview_posts(
    client: &reqwest::Client,
    query: &str,
    cursor: Option<&str>,
    limit: usize,
    options: &AppViewSearchOptions,
) -> (Vec<BskyPost>, Option<String>) {
    let mut url = format!(
        "{}/xrpc/app.bsky.feed.searchPosts?q={}&limit={}",
        appview_base_url(),
        urlencoding::encode(query),
        limit.clamp(1, 100),
    );
    if let Some(c) = cursor {
        url.push_str(&format!("&cursor={}", urlencoding::encode(c)));
    }
    if let Some(since) = options.since {
        url.push_str(&format!(
            "&since={}",
            urlencoding::encode(&since.to_rfc3339())
        ));
    }
    if let Some(until) = options.until {
        url.push_str(&format!(
            "&until={}",
            urlencoding::encode(&until.to_rfc3339())
        ));
    }
    if let Some(author) = &options.author {
        url.push_str(&format!("&author={}", urlencoding::encode(author)));
    }
    if let Some(tag) = &options.tag {
        url.push_str(&format!("&tag={}", urlencoding::encode(tag)));
    }

    let resp = match client.get(&url).send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("[atp::search_appview_posts] AppView フェッチ失敗: {}", e);
            return (vec![], None);
        }
    };

    if !resp.status().is_success() {
        tracing::error!(
            "[atp::search_appview_posts] AppView がエラーを返しました: {} ({})",
            resp.status(),
            url
        );
        return (vec![], None);
    }
    let json: serde_json::Value = match resp.json().await {
        Ok(j) => j,
        Err(e) => {
            tracing::error!("[atp::search_appview_posts] AppView JSON パース失敗: {}", e);
            return (vec![], None);
        }
    };

    let cursor_next = json["cursor"].as_str().map(str::to_string);
    let posts: Vec<BskyPost> = json["posts"]
        .as_array()
        .map(|arr| arr.iter().filter_map(BskyPost::from_post_view).collect())
        .unwrap_or_default();

    (posts, cursor_next)
}

/// PDS に対して `com.atproto.server.createSession` を呼び出し、セッションを取得する。
///
/// `identifier` はハンドルまたは DID。`password` は App Password を推奨。
pub async fn create_atp_session(
    client: &reqwest::Client,
    pds_endpoint: &str,
    identifier: &str,
    password: &str,
) -> Result<AtpSession, String> {
    let resp = client
        .post(format!(
            "{}/xrpc/com.atproto.server.createSession",
            pds_endpoint
        ))
        .json(&serde_json::json!({
            "identifier": identifier,
            "password": password,
        }))
        .send()
        .await
        .map_err(|e| format!("createSession HTTP エラー: {}", e))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("createSession 失敗 ({}): {}", status, body));
    }

    let session: CreateSessionResp = resp
        .json()
        .await
        .map_err(|e| format!("createSession パースエラー: {}", e))?;

    Ok(AtpSession {
        did: session.did,
        handle: session.handle,
        access_jwt: session.access_jwt,
        refresh_jwt: session.refresh_jwt,
    })
}

/// PDS に `app.bsky.feed.post` レコードを作成する。
///
/// 成功時は `(at_uri, cid)` を返す。
pub async fn create_atp_post(
    client: &reqwest::Client,
    session: &AtpSession,
    pds_endpoint: &str,
    text: &str,
    created_at: DateTime<Utc>,
) -> Result<(String, String), String> {
    let record = serde_json::json!({
        "$type": "app.bsky.feed.post",
        "text": text,
        "createdAt": created_at.to_rfc3339(),
        "langs": ["ja"],
    });

    let req_body = CreateRecordReq {
        repo: &session.did,
        collection: "app.bsky.feed.post",
        record,
    };

    let resp = client
        .post(format!(
            "{}/xrpc/com.atproto.repo.createRecord",
            pds_endpoint
        ))
        .bearer_auth(&session.access_jwt)
        .json(&req_body)
        .send()
        .await
        .map_err(|e| format!("createRecord HTTP エラー: {}", e))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Err(format!("createRecord 失敗 ({}): {}", status, body));
    }

    let result: CreateRecordResp = resp
        .json()
        .await
        .map_err(|e| format!("createRecord パースエラー: {}", e))?;

    Ok((result.uri, result.cid))
}

impl<'a> From<&'a BskyProfile> for crate::repository::BskyActorProfile<'a> {
    fn from(p: &'a BskyProfile) -> Self {
        Self {
            at_did: &p.did,
            handle: &p.handle,
            display_name: p.display_name.as_deref(),
            avatar_url: p.avatar.as_deref(),
            banner_url: p.banner.as_deref(),
        }
    }
}

/// 投稿の作者としてのアクター（投稿一覧の `author` はバナーを含まない）。
impl<'a> From<&'a BskyPost> for crate::repository::BskyActorProfile<'a> {
    fn from(p: &'a BskyPost) -> Self {
        Self {
            at_did: &p.author_did,
            handle: &p.author_handle,
            display_name: p.author_display_name.as_deref(),
            avatar_url: p.author_avatar.as_deref(),
            banner_url: None,
        }
    }
}
