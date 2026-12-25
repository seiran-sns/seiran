//! AT Protocol PDS リポジトリ管理
//!
//! MST (Merkle Search Tree) の構築、commit の P-256 署名、CAR ファイルの生成、
//! および subscribeRepos WebSocket フレームの構築を担当する。

use argon2::password_hash::rand_core::{OsRng, RngCore};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hex;
pub use ipld_core::cid::Cid;
use ipld_core::ipld::Ipld;
use multihash::Multihash;
use p256::ecdsa::{signature::Signer, SigningKey};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

// ─────────────────────────────────────────────────────────────────────────────
// エラー型
// ─────────────────────────────────────────────────────────────────────────────

#[derive(Debug, thiserror::Error)]
pub enum RepoError {
    #[error("CBOR エンコードエラー: {0}")]
    Cbor(String),
    #[error("鍵エラー: {0}")]
    Key(String),
    #[error("CID パースエラー: {0}")]
    CidParse(String),
}

// ─────────────────────────────────────────────────────────────────────────────
// CID ヘルパー
// ─────────────────────────────────────────────────────────────────────────────

/// DAG-CBOR バイト列から CIDv1 (codec=dag-cbor, hash=sha2-256) を計算する。
pub fn cid_from_dagcbor(cbor: &[u8]) -> Cid {
    let hash = Sha256::digest(cbor);
    // SHA-256 multihash: code=0x12, digest_len=32
    let mh = Multihash::<64>::wrap(0x12, hash.as_slice()).expect("multihash wrap");
    Cid::new_v1(0x71, mh) // 0x71 = dag-cbor
}

/// CID を base32lower 文字列に変換する（例: "bafyrei..."）。
pub fn cid_to_string(cid: &Cid) -> String {
    cid.to_string()
}

/// AT Protocol の JSON 表現（CID リンク → `{"$link": "..."}`、バイト列 → `{"$bytes": "..."}`）を
/// `Ipld` に変換する。`seiran-api::handlers::xrpc::repo::ipld_to_json`（getRecord/listRecords が
/// 使うデコード側）の逆変換で、`com.atproto.repo.createRecord`/`putRecord` が外部クライアントから
/// 受け取った任意コレクションのレコードJSONをコミットする際に使う。
pub fn json_to_ipld(value: &serde_json::Value) -> Result<Ipld, RepoError> {
    match value {
        serde_json::Value::Null => Ok(Ipld::Null),
        serde_json::Value::Bool(b) => Ok(Ipld::Bool(*b)),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Ok(Ipld::Integer(i as i128))
            } else if let Some(f) = n.as_f64() {
                Ok(Ipld::Float(f))
            } else {
                Err(RepoError::Cbor("数値をi64/f64に変換できません".to_string()))
            }
        }
        serde_json::Value::String(s) => Ok(Ipld::String(s.clone())),
        serde_json::Value::Array(a) => {
            let items = a.iter().map(json_to_ipld).collect::<Result<Vec<_>, _>>()?;
            Ok(Ipld::List(items))
        }
        serde_json::Value::Object(o) => {
            if let Some(serde_json::Value::String(link)) = o.get("$link") {
                if o.len() == 1 {
                    return Ok(Ipld::Link(cid_from_str(link)?));
                }
            }
            if let Some(serde_json::Value::String(b64)) = o.get("$bytes") {
                if o.len() == 1 {
                    let bytes = URL_SAFE_NO_PAD
                        .decode(b64)
                        .map_err(|e| RepoError::Cbor(format!("$bytes デコード失敗: {}", e)))?;
                    return Ok(Ipld::Bytes(bytes));
                }
            }
            let mut map = BTreeMap::new();
            for (k, v) in o {
                map.insert(k.clone(), json_to_ipld(v)?);
            }
            Ok(Ipld::Map(map))
        }
    }
}

/// `json_to_ipld` の逆変換。`Ipld` を AT Protocol の JSON表現
/// （CIDリンク→`{"$link": "..."}`、バイト列→`{"$bytes": "..."}`）に変換する。
/// `seiran-api::handlers::xrpc::repo` の `getRecord`/`listRecords` と、既存DID転入フロー
/// （CARから取り出した生DAG-CBORバイト列を`commit_generic_record`/`commit_post_record`へ渡す前の
/// JSON化）の両方で使う。
pub fn ipld_to_json(ipld: &Ipld) -> serde_json::Value {
    match ipld {
        Ipld::Null => serde_json::Value::Null,
        Ipld::Bool(b) => serde_json::Value::Bool(*b),
        Ipld::Integer(i) => serde_json::json!(i),
        Ipld::Float(f) => serde_json::json!(f),
        Ipld::String(s) => serde_json::Value::String(s.clone()),
        Ipld::Bytes(b) => serde_json::json!({ "$bytes": URL_SAFE_NO_PAD.encode(b) }),
        Ipld::List(l) => serde_json::Value::Array(l.iter().map(ipld_to_json).collect()),
        Ipld::Map(m) => serde_json::Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), ipld_to_json(v)))
                .collect(),
        ),
        Ipld::Link(cid) => serde_json::json!({ "$link": cid.to_string() }),
    }
}

/// DAG-CBORバイト列をJSON値へデコードする（`ipld_to_json`の合成）。
/// CARからデコードした生レコードバイト列を扱う既存DID転入フローで使う。
pub fn decode_dagcbor_to_json(cbor: &[u8]) -> Result<serde_json::Value, RepoError> {
    let ipld: Ipld =
        serde_ipld_dagcbor::from_slice(cbor).map_err(|e| RepoError::Cbor(e.to_string()))?;
    Ok(ipld_to_json(&ipld))
}

/// レコードのJSON値をDAG-CBORへエンコードし、CIDを計算する
/// （`com.atproto.repo.createRecord`/`putRecord` 用）。
pub fn encode_generic_record(value: &serde_json::Value) -> Result<(Vec<u8>, Cid), RepoError> {
    let ipld = json_to_ipld(value)?;
    let cbor = serde_ipld_dagcbor::to_vec(&ipld).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

/// レコードのJSON値から blob の CID を再帰的に収集する
/// （`{"$type":"blob","ref":{"$link":"..."}}` パターンを検出）。
/// `subscribeRepos` フレームの `blobs` フィールドに積む対象を決めるために使う。
pub fn collect_blob_cids(value: &serde_json::Value) -> Vec<Cid> {
    let mut out = Vec::new();
    collect_blob_cids_inner(value, &mut out);
    out
}

fn collect_blob_cids_inner(value: &serde_json::Value, out: &mut Vec<Cid>) {
    match value {
        serde_json::Value::Object(o) => {
            if o.get("$type").and_then(|v| v.as_str()) == Some("blob") {
                if let Some(link) = o
                    .get("ref")
                    .and_then(|r| r.get("$link"))
                    .and_then(|l| l.as_str())
                {
                    if let Ok(cid) = cid_from_str(link) {
                        out.push(cid);
                    }
                }
            }
            for v in o.values() {
                collect_blob_cids_inner(v, out);
            }
        }
        serde_json::Value::Array(a) => {
            for v in a {
                collect_blob_cids_inner(v, out);
            }
        }
        _ => {}
    }
}

/// blob の CID のうち sha256 multihash のものを、`media_files.sha256` と同じ hex にして返す
/// （blob の raw CID は multihash がバイト列の sha256 そのもの）。
pub fn sha256_hexes_of_blob_cids(cids: &[Cid]) -> Vec<String> {
    cids.iter()
        .filter(|cid| cid.hash().code() == 0x12)
        .map(|cid| hex::encode(cid.hash().digest()))
        .collect()
}

/// CID 文字列をパースする。
pub fn cid_from_str(s: &str) -> Result<Cid, RepoError> {
    s.parse::<Cid>()
        .map_err(|e| RepoError::CidParse(e.to_string()))
}

// ─────────────────────────────────────────────────────────────────────────────
// TID 生成（AT Protocol の rkey 形式）
// ─────────────────────────────────────────────────────────────────────────────
//
// TID = 53bit マイクロ秒タイムスタンプ || 10bit クロックID
// base32sortable 13 文字に変換（alphabet: 234567abcdefghijklmnopqrstuvwxyz）

const S32_CHARS: &[u8] = b"234567abcdefghijklmnopqrstuvwxyz";

pub fn generate_tid() -> String {
    let ts_us = chrono::Utc::now().timestamp_micros() as u64;
    let clock_id = (OsRng.next_u32() as u64) & 0x3FF;
    let value = (ts_us << 10) | clock_id;
    let mut chars = [0u8; 13];
    let mut v = value;
    for i in (0..13).rev() {
        chars[i] = S32_CHARS[(v & 0x1F) as usize];
        v >>= 5;
    }
    String::from_utf8(chars.to_vec()).expect("S32_CHARS は ASCII のみのため常に有効")
}

// ─────────────────────────────────────────────────────────────────────────────
// MST (Merkle Search Tree) 構築
// ─────────────────────────────────────────────────────────────────────────────
//
// AT Protocol MST の高さ（layer）は SHA-256(key) の base32lower（RFC 4648 lowercase）で
// 先頭の 'a'（= 0b00000 = 0）の個数によって決まる。
// 同じ layer のキーが同じノードに入り、layer の低いキーはサブツリーに降りる。

fn leading_zeros_on_hash(key: &str) -> u32 {
    let hash = Sha256::digest(key.as_bytes());
    let b32 = base32::encode(
        base32::Alphabet::RFC4648 { padding: false },
        hash.as_slice(),
    )
    .to_lowercase();
    b32.chars().take_while(|&c| c == 'a').count() as u32
}

fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
    a.iter()
        .zip(b.iter())
        .take_while(|(ca, cb)| ca == cb)
        .count()
}

// MST ノード（DAG-CBOR シリアライズ用）— canonical 順: e (0x65) < l (0x6c)
#[derive(Serialize)]
struct MstNode {
    e: Vec<MstEntry>,
    l: Option<Cid>,
}

// MST エントリ — canonical 順: k (0x6b) < p (0x70) < t (0x74) < v (0x76)
#[derive(Serialize)]
struct MstEntry {
    #[serde(with = "serde_bytes")]
    k: Vec<u8>,
    p: u32,
    t: Option<Cid>,
    v: Cid,
}

type Blocks = Vec<(Cid, Vec<u8>)>;

/// ソート済みの (key, record_cid) リストから MST を構築する。
/// (root_cid, blocks) を返す。
pub fn build_mst(entries: &[(String, Cid)]) -> Result<(Cid, Blocks), RepoError> {
    if entries.is_empty() {
        let node = MstNode { e: vec![], l: None };
        let cbor = serde_ipld_dagcbor::to_vec(&node).map_err(|e| RepoError::Cbor(e.to_string()))?;
        let cid = cid_from_dagcbor(&cbor);
        return Ok((cid, vec![(cid, cbor)]));
    }
    let layer = entries
        .iter()
        .map(|(k, _)| leading_zeros_on_hash(k))
        .max()
        .unwrap_or(0);
    build_layer(entries, layer)
}

fn build_layer(entries: &[(String, Cid)], layer: u32) -> Result<(Cid, Blocks), RepoError> {
    let mut blocks: Blocks = vec![];
    let mut node_entries: Vec<MstEntry> = vec![];
    let mut subtree_buf: Vec<(String, Cid)> = vec![];
    let mut left_subtree: Option<Cid> = None;
    let mut prev_key_bytes: Vec<u8> = vec![];

    let flush_subtree = |subtree_buf: &mut Vec<(String, Cid)>,
                         blocks: &mut Blocks|
     -> Result<Option<Cid>, RepoError> {
        if subtree_buf.is_empty() {
            return Ok(None);
        }
        let (sc, sb) = build_layer(subtree_buf, layer.saturating_sub(1))?;
        blocks.extend(sb);
        subtree_buf.clear();
        Ok(Some(sc))
    };

    for (key, cid) in entries {
        let h = leading_zeros_on_hash(key);
        let key_bytes = key.as_bytes();

        if h < layer {
            subtree_buf.push((key.clone(), *cid));
        } else {
            // h == layer
            let sc = flush_subtree(&mut subtree_buf, &mut blocks)?;
            if node_entries.is_empty() {
                left_subtree = sc;
            } else {
                node_entries.last_mut().unwrap().t = sc;
            }

            let prefix_len = common_prefix_len(&prev_key_bytes, key_bytes);
            prev_key_bytes = key_bytes.to_vec();

            node_entries.push(MstEntry {
                p: prefix_len as u32,
                k: key_bytes[prefix_len..].to_vec(),
                v: *cid,
                t: None,
            });
        }
    }

    // 末尾のサブツリーを処理
    if !subtree_buf.is_empty() {
        let (sc, sb) = build_layer(&subtree_buf, layer.saturating_sub(1))?;
        blocks.extend(sb);
        if node_entries.is_empty() {
            left_subtree = Some(sc);
        } else {
            node_entries.last_mut().unwrap().t = Some(sc);
        }
    }

    let node = MstNode {
        e: node_entries,
        l: left_subtree,
    };
    let cbor = serde_ipld_dagcbor::to_vec(&node).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    blocks.push((cid, cbor));

    Ok((cid, blocks))
}

// ─────────────────────────────────────────────────────────────────────────────
// Commit 生成と P-256 署名
// ─────────────────────────────────────────────────────────────────────────────

// 未署名 commit
// canonical 順: did(3) < rev(3) < data(4) < prev(4) < version(7)
// ただし同長は辞書順: did < rev ('d' < 'r'), data < prev ('d' < 'p')
#[derive(Serialize)]
struct UnsignedCommit {
    data: Cid,
    did: String,
    prev: Option<Cid>,
    rev: String,
    version: u64,
}

// 署名済み commit (sig を追加)
// canonical 順: did(3) < rev(3) < sig(3) < data(4) < prev(4) < version(7)
// 同長 3: did < rev < sig ('d' < 'r' < 's')
#[derive(Serialize)]
struct SignedCommit {
    data: Cid,
    did: String,
    prev: Option<Cid>,
    rev: String,
    #[serde(with = "serde_bytes")]
    sig: Vec<u8>,
    version: u64,
}

/// commit を生成して P-256 で署名し、(commit_cid, commit_cbor) を返す。
///
/// - `signing_key`: actors.at_signing_key_pem から復元したユーザー固有の鍵
/// - 署名は未署名 commit の DAG-CBOR バイト列に対して行われる（内部で SHA-256 適用）
pub fn create_commit(
    did: &str,
    rev: &str,
    mst_root: Cid,
    prev: Option<Cid>,
    signing_key: &SigningKey,
) -> Result<(Cid, Vec<u8>), RepoError> {
    let unsigned = UnsignedCommit {
        data: mst_root,
        did: did.to_string(),
        prev,
        rev: rev.to_string(),
        version: 3,
    };
    let unsigned_cbor =
        serde_ipld_dagcbor::to_vec(&unsigned).map_err(|e| RepoError::Cbor(e.to_string()))?;

    // p256 Signer::sign は内部で SHA-256 を適用する。
    // RustCrypto の署名はデフォルトで "low-S" に正規化されない（ECDSA の malleability により
    // 数学的にはどちらも有効な署名だが、AT Protocol の検証（indigo の HashAndVerify）は
    // low-S 形式を必須としており、high-S のまま送ると about 50% の確率で
    // 「cryptographic signature invalid」としてリジェクトされる。normalize_s() で矯正する。
    let sig: p256::ecdsa::Signature = signing_key.sign(&unsigned_cbor);
    let sig = sig.normalize_s();
    let sig_bytes = sig.to_bytes().to_vec(); // IEEE P1363: R(32) || S(32) = 64 bytes

    let signed = SignedCommit {
        data: mst_root,
        did: did.to_string(),
        prev,
        rev: rev.to_string(),
        sig: sig_bytes,
        version: 3,
    };
    let commit_cbor =
        serde_ipld_dagcbor::to_vec(&signed).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let commit_cid = cid_from_dagcbor(&commit_cbor);

    Ok((commit_cid, commit_cbor))
}

// ─────────────────────────────────────────────────────────────────────────────
// CAR ファイルエンコーダ (CARv1)
// ─────────────────────────────────────────────────────────────────────────────
//
// フォーマット:
//   varint(header_len) + header_cbor
//   [varint(cid_len + block_len) + cid_raw_bytes + block_bytes] * n
//
// header_cbor = {"roots": [commit_cid], "version": 1}
// cid_raw_bytes = CIDv1 のバイト列（multibase prefix なし）

pub fn encode_car(root_cid: &Cid, blocks: &[(Cid, Vec<u8>)]) -> Result<Vec<u8>, RepoError> {
    // ヘッダー: {"roots": [CID], "version": 1}
    // canonical 順: roots(5) < version(7)
    let mut header_map: BTreeMap<String, Ipld> = BTreeMap::new();
    header_map.insert("roots".to_string(), Ipld::List(vec![Ipld::Link(*root_cid)]));
    header_map.insert("version".to_string(), Ipld::Integer(1));
    let header_cbor = serde_ipld_dagcbor::to_vec(&Ipld::Map(header_map))
        .map_err(|e| RepoError::Cbor(e.to_string()))?;

    let mut car = vec![];
    encode_uvarint(header_cbor.len() as u64, &mut car);
    car.extend_from_slice(&header_cbor);

    for (cid, block) in blocks {
        let cid_bytes = cid.to_bytes(); // raw CID bytes (no multibase prefix)
        let total = cid_bytes.len() + block.len();
        encode_uvarint(total as u64, &mut car);
        car.extend_from_slice(&cid_bytes);
        car.extend_from_slice(block);
    }

    Ok(car)
}

fn encode_uvarint(mut n: u64, buf: &mut Vec<u8>) {
    loop {
        let byte = (n & 0x7F) as u8;
        n >>= 7;
        if n == 0 {
            buf.push(byte);
            break;
        }
        buf.push(byte | 0x80);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// app.bsky.feed.post レコード（Facet 型を含む）
// ─────────────────────────────────────────────────────────────────────────────

/// AT Protocol Facet の index（UTF-8 バイトオフセット）
/// canonical 順: byteEnd(7) < byteStart(9)
#[derive(Serialize)]
pub struct BskyFacetIndex {
    #[serde(rename = "byteEnd")]
    pub byte_end: usize,
    #[serde(rename = "byteStart")]
    pub byte_start: usize,
}

/// Facet feature: mention
/// canonical 順: did(3) < $type(5)
#[derive(Serialize)]
pub struct BskyFacetMention {
    pub did: String,
    #[serde(rename = "$type")]
    pub kind: String,
}

/// Facet feature: link
/// canonical 順: uri(3) < $type(5)
#[derive(Serialize)]
pub struct BskyFacetLink {
    pub uri: String,
    #[serde(rename = "$type")]
    pub kind: String,
}

/// Facet feature: tag（ハッシュタグ）
/// canonical 順: tag(3) < $type(5)
#[derive(Serialize)]
pub struct BskyFacetTag {
    pub tag: String,
    #[serde(rename = "$type")]
    pub kind: String,
}

/// Facet feature（mention/link/tag のいずれか）。untagged なので各バリアントの
/// フィールドがそのまま `features[]` の要素として直列化される。
#[derive(Serialize)]
#[serde(untagged)]
pub enum BskyFacetFeature {
    Mention(BskyFacetMention),
    Link(BskyFacetLink),
    Tag(BskyFacetTag),
}

/// AT Protocol リッチテキスト Facet（`app.bsky.richtext.facet`）
/// canonical 順: index(5) < features(8)
#[derive(Serialize)]
pub struct BskyFacet {
    pub index: BskyFacetIndex,
    pub features: Vec<BskyFacetFeature>,
}

/// 画像添付情報（`app.bsky.embed.images` 生成用）
#[derive(Debug)]
pub struct BskyImage {
    /// 保存済みバイナリの SHA-256（hex）— raw CIDv1 の生成に使用
    pub sha256_hex: String,
    pub mime_type: String,
    pub size: i64,
    pub width: i32,
    pub height: i32,
    pub alt: String,
}

/// SHA-256 ハッシュ（hex 文字列）から CIDv1 (raw codec=0x55) を生成する。
/// AT Protocol Blob 参照で使用する。
pub fn cid_from_sha256_hex(sha256_hex: &str) -> Result<Cid, RepoError> {
    let bytes = hex::decode(sha256_hex)
        .map_err(|e| RepoError::CidParse(format!("SHA-256 hex デコード失敗: {}", e)))?;
    let mh = Multihash::<64>::wrap(0x12, &bytes)
        .map_err(|e| RepoError::CidParse(format!("multihash wrap 失敗: {}", e)))?;
    Ok(Cid::new_v1(0x55, mh))
}

// ─────────────────────────────────────────────────────────────────────────────
// app.bsky.feed.post の reply フィールド型
// ─────────────────────────────────────────────────────────────────────────────

/// AT Protocol ポスト参照（uri + cid）。
/// canonical 順: cid(3) < uri(3) → 同長は辞書順: c < u
#[derive(Serialize)]
pub struct BskyRefRecord {
    pub cid: String,
    pub uri: String,
}

/// app.bsky.feed.post の reply フィールド。
/// canonical 順: root(4) < parent(6)
#[derive(Serialize)]
pub struct BskyPostReply {
    pub root: BskyRefRecord,
    pub parent: BskyRefRecord,
}

// ─────────────────────────────────────────────────────────────────────────────
// app.bsky.feed.post レコード構造体
// ─────────────────────────────────────────────────────────────────────────────

// canonical 順: text(4) < $type(5) < embed(5) < langs(5) < reply(5) < facets(6) <
//               labels(6) < createdAt(9) < seiranPost(10)
// 6文字のキー同士: "facets"(f = 0x66) < "labels"(l = 0x6C)
// 5文字のキー同士: "$type"($ = 0x24) < "embed"(e = 0x65) < "langs"(l = 0x6C) < "reply"(r = 0x72)
#[derive(Serialize)]
struct BskyFeedPost {
    text: String,
    #[serde(rename = "$type")]
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    embed: Option<Ipld>,
    /// 投稿の言語（ISO 639-1）。0〜1件（seiranのUIは単一言語選択のみ、#TODO複数選択は非対応）。
    /// 空なら`langs`フィールド自体を省略する（言語情報なし、Misskey互換API等）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    langs: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply: Option<BskyPostReply>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    facets: Vec<BskyFacet>,
    #[serde(skip_serializing_if = "Option::is_none")]
    labels: Option<BskySelfLabels>,
    #[serde(rename = "createdAt")]
    created_at: String,
    /// `seiranPost`拡張オブジェクト（他seiranサーバー間の投稿完全再現、#237）。
    /// `SeiranPost`自体は`crate::seiran_post`側でDAG-CBOR canonical順に宣言済みのため
    /// ここでは素の`#[derive(Serialize)]`でネストできる（blob CID参照を持たないため
    /// `embed`と異なり手組みの`Ipld`変換は不要）。
    #[serde(rename = "seiranPost", skip_serializing_if = "Option::is_none")]
    seiran_post: Option<crate::seiran_post::SeiranPost>,
}

/// `com.atproto.label.defs#selfLabels`。canonical 順: $type(5) < values(6)
#[derive(Serialize)]
struct BskySelfLabels {
    #[serde(rename = "$type")]
    kind: String,
    values: Vec<BskySelfLabel>,
}

/// `com.atproto.label.defs#selfLabel`。
#[derive(Serialize)]
struct BskySelfLabel {
    val: String,
}

// ─────────────────────────────────────────────────────────────────────────────
// app.bsky.feed.repost レコード構造体
// ─────────────────────────────────────────────────────────────────────────────

// canonical 順: $type(5) < subject(7) < createdAt(9)
#[derive(Serialize)]
struct BskyFeedRepost {
    #[serde(rename = "$type")]
    kind: String,
    subject: BskyRefRecord,
    #[serde(rename = "createdAt")]
    created_at: String,
}

// ─────────────────────────────────────────────────────────────────────────────
// app.bsky.feed.like レコード構造体（リアクション連携）
// ─────────────────────────────────────────────────────────────────────────────

/// `app.bsky.feed.like` レコード。ATP には絵文字リアクションの概念が無いため、
/// どの絵文字であっても Like として送る。`emoji` は非標準の拡張フィールド
/// （seiran 独自。公式 Bluesky クライアントは無視するだけのはず）。
/// `seiran_reaction_id` も同様の非標準拡張フィールドで、`reactions.id` をそのまま載せる。
/// このLikeが自分自身のfirehose経由で戻ってきた際、通知の重複排除トークンとして使う
/// （`notifications.reaction_id`、`docs/protocols.md` 8節）。
/// フィールド宣言順は出力に影響しない（`serde_ipld_dagcbor` がキーをcanonical順に
/// 自動ソートする、`docs/skill_atp_rust_programming.md`参照）。
#[derive(Serialize)]
struct BskyFeedLike {
    #[serde(rename = "$type")]
    kind: String,
    subject: BskyRefRecord,
    #[serde(rename = "createdAt")]
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    emoji: Option<String>,
    #[serde(rename = "seiranReactionId", skip_serializing_if = "Option::is_none")]
    seiran_reaction_id: Option<i64>,
}

// ─────────────────────────────────────────────────────────────────────────────
// Bsky embed 種別
// ─────────────────────────────────────────────────────────────────────────────

/// AT Protocol ポスト embed の種別。
pub enum BskyEmbed {
    Images(Vec<BskyImage>),
    Record {
        uri: String,
        cid: String,
    },
    External {
        url: String,
        title: String,
        description: String,
        thumb: Option<BskyImage>,
    },
    /// Bsky公式動画パイプライン（`app.bsky.video.uploadVideo`）で発行された
    /// blob CIDを使った動画embed。`bsky_video_status='ready'`の場合のみ使用する。
    Video {
        cid: String,
        mime_type: String,
        size: i64,
        width: i32,
        height: i32,
    },
    /// `app.bsky.embed.recordWithMedia`（引用＋メディアの併記）。`media`は
    /// `Images`/`Video`/`External`のいずれか（`Record`/`RecordWithMedia`は不正、
    /// `encode_bsky_feed_post`でエラーにする）。
    RecordWithMedia {
        uri: String,
        cid: String,
        media: Box<BskyEmbed>,
    },
}

/// `app.bsky.embed.record`（引用ポスト）の Ipld を構築する。
fn build_embed_record_ipld(uri: &str, cid_str: &str) -> Ipld {
    let mut record = BTreeMap::new();
    record.insert("cid".to_string(), Ipld::String(cid_str.to_string()));
    record.insert("uri".to_string(), Ipld::String(uri.to_string()));

    let mut embed = BTreeMap::new();
    embed.insert(
        "$type".to_string(),
        Ipld::String("app.bsky.embed.record".to_string()),
    );
    embed.insert("record".to_string(), Ipld::Map(record));
    Ipld::Map(embed)
}

/// `app.bsky.embed.recordWithMedia`（引用＋メディア併記）の Ipld を構築する。
/// `media`は`build_embed_images_ipld`/`build_embed_video_ipld`/`build_embed_external_ipld`
/// のいずれかが返す（既に`$type`付きの）Ipldをそのまま渡す。
///
/// canonical 順: $type(5) < media(5) < record(6)（同長の$typeとmediaは辞書順で$typeが先）
fn build_embed_record_with_media_ipld(uri: &str, cid_str: &str, media: Ipld) -> Ipld {
    let record_view = build_embed_record_ipld(uri, cid_str);

    let mut embed = BTreeMap::new();
    embed.insert(
        "$type".to_string(),
        Ipld::String("app.bsky.embed.recordWithMedia".to_string()),
    );
    embed.insert("media".to_string(), media);
    embed.insert("record".to_string(), record_view);
    Ipld::Map(embed)
}

/// `app.bsky.embed.external`（URL カード）の Ipld を構築する。
fn build_embed_external_ipld(
    url: &str,
    title: &str,
    description: &str,
    thumb: Option<&BskyImage>,
) -> Result<Ipld, RepoError> {
    let mut external = BTreeMap::new();
    external.insert(
        "description".to_string(),
        Ipld::String(description.to_string()),
    );
    if let Some(thumb) = thumb {
        external.insert(
            "thumb".to_string(),
            build_blob_ipld(&thumb.sha256_hex, &thumb.mime_type, thumb.size)?,
        );
    }
    external.insert("title".to_string(), Ipld::String(title.to_string()));
    external.insert("uri".to_string(), Ipld::String(url.to_string()));

    let mut embed = BTreeMap::new();
    embed.insert(
        "$type".to_string(),
        Ipld::String("app.bsky.embed.external".to_string()),
    );
    embed.insert("external".to_string(), Ipld::Map(external));
    Ok(Ipld::Map(embed))
}

/// AT Protocol の `blob` 参照 Ipld を構築する（`app.bsky.embed.images` の画像・
/// `app.bsky.actor.profile` の avatar など、blob 参照を持つ全レコードで共有する）。
///
/// blob: canonical 順 ref(3) < size(4) < $type(5) < mimeType(8)
/// ref は CID リンク（DAG-CBOR tag 42）を直接持つ
fn build_blob_ipld(sha256_hex: &str, mime_type: &str, size: i64) -> Result<Ipld, RepoError> {
    let blob_cid = cid_from_sha256_hex(sha256_hex)?;
    build_blob_ipld_from_cid_value(blob_cid, mime_type, size)
}

/// `build_blob_ipld`と同じblob参照Ipldを、sha256からではなく既知のCID文字列から
/// 直接構築する（Bsky公式動画パイプラインが発行したCIDのように、seiran側で
/// バイナリを保持していない/sha256から逆算できないケース向け）。
fn build_blob_ipld_from_cid(cid_str: &str, mime_type: &str, size: i64) -> Result<Ipld, RepoError> {
    let blob_cid = cid_from_str(cid_str)?;
    build_blob_ipld_from_cid_value(blob_cid, mime_type, size)
}

fn build_blob_ipld_from_cid_value(
    blob_cid: Cid,
    mime_type: &str,
    size: i64,
) -> Result<Ipld, RepoError> {
    let mut blob_map = BTreeMap::new();
    blob_map.insert("ref".to_string(), Ipld::Link(blob_cid));
    blob_map.insert("size".to_string(), Ipld::Integer(size as i128));
    blob_map.insert("$type".to_string(), Ipld::String("blob".to_string()));
    blob_map.insert("mimeType".to_string(), Ipld::String(mime_type.to_string()));
    Ok(Ipld::Map(blob_map))
}

/// `app.bsky.embed.video` の Ipld ツリーを構築する。
fn build_embed_video_ipld(
    cid_str: &str,
    mime_type: &str,
    size: i64,
    width: i32,
    height: i32,
) -> Result<Ipld, RepoError> {
    let blob_map = build_blob_ipld_from_cid(cid_str, mime_type, size)?;

    let mut embed = BTreeMap::new();
    embed.insert("alt".to_string(), Ipld::String(String::new()));
    embed.insert(
        "$type".to_string(),
        Ipld::String("app.bsky.embed.video".to_string()),
    );
    embed.insert("video".to_string(), blob_map);
    if width > 0 && height > 0 {
        let mut aspect = BTreeMap::new();
        aspect.insert("width".to_string(), Ipld::Integer(width as i128));
        aspect.insert("height".to_string(), Ipld::Integer(height as i128));
        embed.insert("aspectRatio".to_string(), Ipld::Map(aspect));
    }
    Ok(Ipld::Map(embed))
}

/// `app.bsky.embed.images` の Ipld ツリーを構築する。
fn build_embed_images_ipld(images: &[BskyImage]) -> Result<Ipld, RepoError> {
    let image_list: Result<Vec<Ipld>, RepoError> = images
        .iter()
        .map(|img| {
            let blob_map = build_blob_ipld(&img.sha256_hex, &img.mime_type, img.size)?;

            // aspectRatio: canonical 順 width(5) < height(6)
            let mut aspect = BTreeMap::new();
            aspect.insert("width".to_string(), Ipld::Integer(img.width as i128));
            aspect.insert("height".to_string(), Ipld::Integer(img.height as i128));

            // image item: canonical 順 alt(3) < image(5) < aspectRatio(11)
            let mut item = BTreeMap::new();
            item.insert("alt".to_string(), Ipld::String(img.alt.clone()));
            item.insert("image".to_string(), blob_map);
            item.insert("aspectRatio".to_string(), Ipld::Map(aspect));

            Ok(Ipld::Map(item))
        })
        .collect();

    // embed: canonical 順 $type(5) < images(6)
    let mut embed = BTreeMap::new();
    embed.insert(
        "$type".to_string(),
        Ipld::String("app.bsky.embed.images".to_string()),
    );
    embed.insert("images".to_string(), Ipld::List(image_list?));

    Ok(Ipld::Map(embed))
}

/// NSFW 指定の添付を持つ投稿に付ける self-label。seiran の NSFW 指定は性的なイラスト等を
/// 想定するため、Bluesky のラベルのうち最も弱い「きわどい」相当を使う（既定ではぼかして
/// 警告を出す。`porn` だと成人向け表示をオンにしていない相手には投稿自体が出ない）。
pub const NSFW_SELF_LABEL: &str = "sexual";

/// 投稿の画像・動画を閲覧注意として扱う self-label（Bluesky のアダルト系ラベルと
/// 不快なメディアのラベル）。
const MEDIA_SELF_LABELS: [&str; 4] = ["sexual", "nudity", "porn", "graphic-media"];

/// `app.bsky.feed.post` レコード（JSON 形）が、添付を閲覧注意にすべき self-label を持つか。
pub fn record_has_media_self_label(record: &serde_json::Value) -> bool {
    record["labels"]["values"].as_array().is_some_and(|values| {
        values.iter().any(|v| {
            v["val"]
                .as_str()
                .is_some_and(|val| MEDIA_SELF_LABELS.contains(&val))
        })
    })
}

/// `encode_bsky_feed_post` に渡す `app.bsky.feed.post` レコードの中身。
pub struct FeedPostRecord<'a> {
    pub text: &'a str,
    pub created_at_rfc3339: &'a str,
    /// 空なら `facets` フィールドを省略する。
    pub facets: Vec<BskyFacet>,
    /// 画像・引用・URL カード。
    pub embed: Option<BskyEmbed>,
    /// リプライ投稿の返信先。
    pub reply: Option<BskyPostReply>,
    /// Some なら `langs` フィールドを1件の配列として含める（`None`なら省略、
    /// Misskey互換API等、言語情報を送らないクライアントとの後方互換のため）。
    pub lang: Option<String>,
    pub seiran_post: Option<crate::seiran_post::SeiranPost>,
    /// 投稿者自身が付けるラベル（`com.atproto.label.defs#selfLabels` の `val`、例: `sexual`）。
    /// 空なら `labels` フィールドを省略する。
    pub self_labels: Vec<String>,
}

/// `app.bsky.feed.post` レコードの DAG-CBOR バイト列と CID を生成する。
pub fn encode_bsky_feed_post(record: FeedPostRecord<'_>) -> Result<(Vec<u8>, Cid), RepoError> {
    let FeedPostRecord {
        text,
        created_at_rfc3339,
        facets,
        embed,
        reply,
        lang,
        seiran_post,
        self_labels,
    } = record;
    let embed = match embed {
        None => None,
        Some(BskyEmbed::Images(images)) => {
            if images.is_empty() {
                None
            } else {
                Some(build_embed_images_ipld(&images)?)
            }
        }
        Some(BskyEmbed::Record { uri, cid }) => Some(build_embed_record_ipld(&uri, &cid)),
        Some(BskyEmbed::External {
            url,
            title,
            description,
            thumb,
        }) => Some(build_embed_external_ipld(
            &url,
            &title,
            &description,
            thumb.as_ref(),
        )?),
        Some(BskyEmbed::Video {
            cid,
            mime_type,
            size,
            width,
            height,
        }) => Some(build_embed_video_ipld(
            &cid, &mime_type, size, width, height,
        )?),
        Some(BskyEmbed::RecordWithMedia { uri, cid, media }) => {
            let media_ipld = match *media {
                BskyEmbed::Images(images) if !images.is_empty() => {
                    build_embed_images_ipld(&images)?
                }
                BskyEmbed::External {
                    url,
                    title,
                    description,
                    thumb,
                } => build_embed_external_ipld(&url, &title, &description, thumb.as_ref())?,
                BskyEmbed::Video {
                    cid,
                    mime_type,
                    size,
                    width,
                    height,
                } => build_embed_video_ipld(&cid, &mime_type, size, width, height)?,
                _ => return Err(RepoError::Cbor(
                    "recordWithMedia: media は Images/Video/External のいずれかである必要がある"
                        .to_string(),
                )),
            };
            Some(build_embed_record_with_media_ipld(&uri, &cid, media_ipld))
        }
    };
    let record = BskyFeedPost {
        text: text.to_string(),
        kind: "app.bsky.feed.post".to_string(),
        embed,
        langs: lang.into_iter().collect(),
        reply,
        facets,
        labels: (!self_labels.is_empty()).then(|| BskySelfLabels {
            kind: "com.atproto.label.defs#selfLabels".to_string(),
            values: self_labels
                .into_iter()
                .map(|val| BskySelfLabel { val })
                .collect(),
        }),
        created_at: created_at_rfc3339.to_string(),
        seiran_post,
    };
    let cbor = serde_ipld_dagcbor::to_vec(&record).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

/// `app.bsky.feed.repost` レコードの DAG-CBOR バイト列と CID を生成する。
pub fn encode_bsky_feed_repost(
    at_uri: &str,
    at_cid: &str,
    created_at_rfc3339: &str,
) -> Result<(Vec<u8>, Cid), RepoError> {
    let record = BskyFeedRepost {
        kind: "app.bsky.feed.repost".to_string(),
        subject: BskyRefRecord {
            cid: at_cid.to_string(),
            uri: at_uri.to_string(),
        },
        created_at: created_at_rfc3339.to_string(),
    };
    let cbor = serde_ipld_dagcbor::to_vec(&record).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

/// `app.bsky.feed.like` レコードの DAG-CBOR バイト列と CID を生成する。
/// `emoji` は非標準の拡張フィールド（Some の場合のみレコードへ含める）。
/// `reaction_id` も非標準拡張フィールド（`seiranReactionId`）で、自分自身の firehose 再受信時の
/// 通知重複排除トークンとして使う（`BskyFeedLike`のドキュメント参照）。
pub fn encode_bsky_feed_like(
    at_uri: &str,
    at_cid: &str,
    created_at_rfc3339: &str,
    emoji: Option<&str>,
    reaction_id: i64,
) -> Result<(Vec<u8>, Cid), RepoError> {
    let record = BskyFeedLike {
        kind: "app.bsky.feed.like".to_string(),
        subject: BskyRefRecord {
            cid: at_cid.to_string(),
            uri: at_uri.to_string(),
        },
        created_at: created_at_rfc3339.to_string(),
        emoji: emoji.map(|s| s.to_string()),
        seiran_reaction_id: Some(reaction_id),
    };
    let cbor = serde_ipld_dagcbor::to_vec(&record).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

/// `app.bsky.actor.profile` レコードの DAG-CBOR バイト列と CID を生成する。
///
/// `description` が Some の場合は bio を、`avatar` が Some の場合は
/// アイコン画像の blob 参照（sha256_hex, mime_type, size）を、`banner` が Some の場合は
/// 背景画像の blob 参照（同形式）を、`pinned_post` が Some の場合は
/// ピン留め投稿への strongRef（uri, cid）を含める（#61。Bsky はピン留め1件のみ対応のため、
/// seiran 側で管理する最大5件のうち最新1件だけをここに渡す）。
pub fn encode_bsky_actor_profile(
    display_name: &str,
    description: Option<&str>,
    avatar: Option<(&str, &str, i64)>,
    banner: Option<(&str, &str, i64)>,
    pinned_post: Option<(&str, &str)>,
    self_labels: &[&str],
    created_at_rfc3339: &str,
) -> Result<(Vec<u8>, Cid), RepoError> {
    // canonical 順: $type(5) < avatar(6) < banner(6) < labels(6) < createdAt(9) <
    // pinnedPost(10) < description(11) < displayName(11)
    // 6文字キー同士: "avatar"(a=0x61) < "banner"(b=0x62) < "labels"(l=0x6c)
    // 11文字キー同士: "description"(e=0x65) < "displayName"(i=0x69)
    #[derive(Serialize)]
    struct BskyActorProfile {
        #[serde(rename = "$type")]
        kind: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        avatar: Option<Ipld>,
        #[serde(skip_serializing_if = "Option::is_none")]
        banner: Option<Ipld>,
        #[serde(skip_serializing_if = "Option::is_none")]
        labels: Option<BskySelfLabels>,
        #[serde(rename = "createdAt")]
        created_at: String,
        #[serde(rename = "pinnedPost", skip_serializing_if = "Option::is_none")]
        pinned_post: Option<BskyRefRecord>,
        #[serde(skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(rename = "displayName")]
        display_name: String,
    }
    let avatar_ipld = match avatar {
        Some((sha256_hex, mime_type, size)) => Some(build_blob_ipld(sha256_hex, mime_type, size)?),
        None => None,
    };
    let banner_ipld = match banner {
        Some((sha256_hex, mime_type, size)) => Some(build_blob_ipld(sha256_hex, mime_type, size)?),
        None => None,
    };
    let record = BskyActorProfile {
        kind: "app.bsky.actor.profile".to_string(),
        avatar: avatar_ipld,
        banner: banner_ipld,
        labels: (!self_labels.is_empty()).then(|| BskySelfLabels {
            kind: "com.atproto.label.defs#selfLabels".to_string(),
            values: self_labels
                .iter()
                .map(|val| BskySelfLabel {
                    val: val.to_string(),
                })
                .collect(),
        }),
        created_at: created_at_rfc3339.to_string(),
        pinned_post: pinned_post.map(|(uri, cid)| BskyRefRecord {
            cid: cid.to_string(),
            uri: uri.to_string(),
        }),
        description: description.map(|s| s.to_string()),
        display_name: display_name.to_string(),
    };
    let cbor = serde_ipld_dagcbor::to_vec(&record).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

/// `chat.bsky.actor.declaration` レコード（Bsky DM受信可否設定、rkey固定`self`）の
/// DAG-CBOR バイト列と CID を生成する。`allow_incoming` は `"all"`/`"none"`/`"following"`。
/// このレコードが無いと、Bluesky公式クライアントは相手（seiranユーザー）へのDM送信を
/// 保守的にブロックする（`docs/protocols.md` 9節参照）。
pub fn encode_chat_actor_declaration(allow_incoming: &str) -> Result<(Vec<u8>, Cid), RepoError> {
    // canonical順: $type(5) < allowIncoming(13)
    #[derive(Serialize)]
    struct ChatActorDeclaration {
        #[serde(rename = "$type")]
        kind: String,
        #[serde(rename = "allowIncoming")]
        allow_incoming: String,
    }
    let record = ChatActorDeclaration {
        kind: "chat.bsky.actor.declaration".to_string(),
        allow_incoming: allow_incoming.to_string(),
    };
    let cbor = serde_ipld_dagcbor::to_vec(&record).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

/// `org.seiran.actor.declaration` レコード（リモートseiranアクターの相互申告マージ用、
/// rkey固定`self`、seiran独自拡張）の DAG-CBOR バイト列と CID を生成する。
/// `chat.bsky.actor.declaration`と同型のパターンで、`app.bsky.actor.profile`本体は
/// 汚さない（他クライアントによるプロフィール丸ごと上書きで消えるリスクがあるため）。
/// `ap_actor_uri`は自分自身のAP Actor URI（`https://{domain}/users/{username}`）の自己申告。
/// 詳細は`docs/protocols.md` 11節参照。
pub fn encode_seiran_actor_declaration(ap_actor_uri: &str) -> Result<(Vec<u8>, Cid), RepoError> {
    // canonical順: $type(5) < apActorUri(10)
    #[derive(Serialize)]
    struct SeiranActorDeclaration {
        #[serde(rename = "$type")]
        kind: String,
        #[serde(rename = "apActorUri")]
        ap_actor_uri: String,
    }
    let record = SeiranActorDeclaration {
        kind: "org.seiran.actor.declaration".to_string(),
        ap_actor_uri: ap_actor_uri.to_string(),
    };
    let cbor = serde_ipld_dagcbor::to_vec(&record).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

/// `app.bsky.notification.declaration` レコード（他のユーザーに投稿の通知を許可する範囲、
/// rkey固定`self`）の DAG-CBOR バイト列と CID を生成する。`allow_subscriptions` は
/// `"followers"`/`"mutuals"`/`"none"`。レコードが無ければ `followers` とみなされる。
pub fn encode_notification_declaration(
    allow_subscriptions: &str,
) -> Result<(Vec<u8>, Cid), RepoError> {
    // canonical順: $type(5) < allowSubscriptions(18)
    #[derive(Serialize)]
    struct NotificationDeclaration {
        #[serde(rename = "$type")]
        kind: String,
        #[serde(rename = "allowSubscriptions")]
        allow_subscriptions: String,
    }
    let record = NotificationDeclaration {
        kind: "app.bsky.notification.declaration".to_string(),
        allow_subscriptions: allow_subscriptions.to_string(),
    };
    let cbor = serde_ipld_dagcbor::to_vec(&record).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

/// `app.bsky.actor.contentVisibilityDeclaration` レコード（アルゴリズムレコメンド
/// （Discoverフィード等）からの除外要求、rkey固定`self`）の DAG-CBOR バイト列と CID を生成する。
/// レコードが存在しない場合は `false`（除外しない）とみなされる。
pub fn encode_content_visibility_declaration(
    hide_from_algorithmic_recommendations: bool,
) -> Result<(Vec<u8>, Cid), RepoError> {
    // canonical順: $type(5) < hideFromAlgorithmicRecommendations(34)
    #[derive(Serialize)]
    struct ContentVisibilityDeclaration {
        #[serde(rename = "$type")]
        kind: String,
        #[serde(rename = "hideFromAlgorithmicRecommendations")]
        hide_from_algorithmic_recommendations: bool,
    }
    let record = ContentVisibilityDeclaration {
        kind: "app.bsky.actor.contentVisibilityDeclaration".to_string(),
        hide_from_algorithmic_recommendations,
    };
    let cbor = serde_ipld_dagcbor::to_vec(&record).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

/// `app.bsky.graph.follow` レコードの DAG-CBOR バイト列と CID を生成する。
pub fn encode_bsky_graph_follow(
    subject_did: &str,
    created_at_rfc3339: &str,
) -> Result<(Vec<u8>, Cid), RepoError> {
    // canonical 順: $type(5) < subject(7) < createdAt(9)
    #[derive(Serialize)]
    struct BskyGraphFollow {
        #[serde(rename = "$type")]
        kind: String,
        subject: String,
        #[serde(rename = "createdAt")]
        created_at: String,
    }
    let record = BskyGraphFollow {
        kind: "app.bsky.graph.follow".to_string(),
        subject: subject_did.to_string(),
        created_at: created_at_rfc3339.to_string(),
    };
    let cbor = serde_ipld_dagcbor::to_vec(&record).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

/// `app.bsky.graph.block` レコードの DAG-CBOR バイト列と CID を生成する。
/// フィールド構成・canonical順は `encode_bsky_graph_follow` と同一（`$type`のみ異なる）。
pub fn encode_bsky_graph_block(
    subject_did: &str,
    created_at_rfc3339: &str,
) -> Result<(Vec<u8>, Cid), RepoError> {
    // canonical 順: $type(5) < subject(7) < createdAt(9)
    #[derive(Serialize)]
    struct BskyGraphBlock {
        #[serde(rename = "$type")]
        kind: String,
        subject: String,
        #[serde(rename = "createdAt")]
        created_at: String,
    }
    let record = BskyGraphBlock {
        kind: "app.bsky.graph.block".to_string(),
        subject: subject_did.to_string(),
        created_at: created_at_rfc3339.to_string(),
    };
    let cbor = serde_ipld_dagcbor::to_vec(&record).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

/// `app.bsky.graph.list` レコードの DAG-CBOR バイト列と CID を生成する（リスト機能 #63）。
/// `purpose` は常に `app.bsky.graph.defs#curatelist`（関心リスト、Bluesky公式アプリの
/// デフォルト分類）固定でよい（モデレーションリストは対象外）。
pub fn encode_bsky_graph_list(
    name: &str,
    created_at_rfc3339: &str,
) -> Result<(Vec<u8>, Cid), RepoError> {
    // canonical 順: name(4) < $type(5) < purpose(7) < createdAt(9)
    #[derive(Serialize)]
    struct BskyGraphList {
        name: String,
        #[serde(rename = "$type")]
        kind: String,
        purpose: String,
        #[serde(rename = "createdAt")]
        created_at: String,
    }
    let record = BskyGraphList {
        name: name.to_string(),
        kind: "app.bsky.graph.list".to_string(),
        purpose: "app.bsky.graph.defs#curatelist".to_string(),
        created_at: created_at_rfc3339.to_string(),
    };
    let cbor = serde_ipld_dagcbor::to_vec(&record).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

/// `app.bsky.graph.listitem` レコードの DAG-CBOR バイト列と CID を生成する（リスト機能 #63）。
/// `list_uri` は対象リストの `at://did:.../app.bsky.graph.list/<rkey>` 形式のURI。
pub fn encode_bsky_graph_listitem(
    list_uri: &str,
    subject_did: &str,
    created_at_rfc3339: &str,
) -> Result<(Vec<u8>, Cid), RepoError> {
    // canonical 順: list(4) < $type(5) < subject(7) < createdAt(9)
    #[derive(Serialize)]
    struct BskyGraphListitem {
        list: String,
        #[serde(rename = "$type")]
        kind: String,
        subject: String,
        #[serde(rename = "createdAt")]
        created_at: String,
    }
    let record = BskyGraphListitem {
        list: list_uri.to_string(),
        kind: "app.bsky.graph.listitem".to_string(),
        subject: subject_did.to_string(),
        created_at: created_at_rfc3339.to_string(),
    };
    let cbor = serde_ipld_dagcbor::to_vec(&record).map_err(|e| RepoError::Cbor(e.to_string()))?;
    let cid = cid_from_dagcbor(&cbor);
    Ok((cbor, cid))
}

// ─────────────────────────────────────────────────────────────────────────────
// subscribeRepos WebSocket フレーム構築
// ─────────────────────────────────────────────────────────────────────────────
//
// 各 WebSocket バイナリフレーム = cbor(header) + cbor(body) （連結、区切りなし）
//
// header: {"op": 1, "t": "#commit"}
// body:   CommitEvt 構造体

pub struct CommitEvtOp {
    pub action: String,   // "create" | "update" | "delete"
    pub path: String,     // "app.bsky.feed.post/<tid>"
    pub cid: Option<Cid>, // delete の場合は None
}

/// `#commit`フレーム（`build_commit_frame`）の内容。フィールドは atproto の`CommitEvt`に対応する。
pub struct CommitFrame<'a> {
    pub seq: i64,
    pub did: &'a str,
    pub commit_cid: &'a Cid,
    pub prev_cid: Option<&'a Cid>,
    pub rev: &'a str,
    pub since: Option<&'a str>,
    pub car_bytes: &'a [u8],
    pub ops: &'a [CommitEvtOp],
    pub blob_cids: &'a [Cid],
    pub time: &'a str,
    pub prev_data: Option<&'a Cid>,
}

pub fn build_commit_frame(frame: &CommitFrame<'_>) -> Result<Vec<u8>, RepoError> {
    let CommitFrame {
        seq,
        did,
        commit_cid,
        prev_cid,
        rev,
        since,
        car_bytes,
        ops,
        blob_cids,
        time,
        prev_data,
    } = *frame;
    // ヘッダー CBOR
    // canonical 順: op(2) < t(1)... wait: "op"(2) vs "t"(1)
    // length 1: "t" → comes first
    // length 2: "op" → comes second
    let mut header_map: BTreeMap<String, Ipld> = BTreeMap::new();
    header_map.insert("op".to_string(), Ipld::Integer(1));
    header_map.insert("t".to_string(), Ipld::String("#commit".to_string()));
    let header_cbor = serde_ipld_dagcbor::to_vec(&Ipld::Map(header_map))
        .map_err(|e| RepoError::Cbor(e.to_string()))?;

    // ボディ CBOR（Ipld::Map で canonical ordering は自動処理）
    let ops_ipld: Vec<Ipld> = ops
        .iter()
        .map(|op| {
            let mut m: BTreeMap<String, Ipld> = BTreeMap::new();
            m.insert("action".to_string(), Ipld::String(op.action.clone()));
            m.insert(
                "cid".to_string(),
                match op.cid {
                    Some(c) => Ipld::Link(c),
                    None => Ipld::Null,
                },
            );
            m.insert("path".to_string(), Ipld::String(op.path.clone()));
            Ipld::Map(m)
        })
        .collect();

    let mut body_map: BTreeMap<String, Ipld> = BTreeMap::new();
    let blobs_ipld: Vec<Ipld> = blob_cids.iter().map(|c| Ipld::Link(*c)).collect();
    body_map.insert("blobs".to_string(), Ipld::List(blobs_ipld));
    body_map.insert("blocks".to_string(), Ipld::Bytes(car_bytes.to_vec()));
    body_map.insert("commit".to_string(), Ipld::Link(*commit_cid));
    body_map.insert("did".to_string(), Ipld::String(did.to_string()));
    body_map.insert("ops".to_string(), Ipld::List(ops_ipld));
    if let Some(c) = prev_cid {
        body_map.insert("prev".to_string(), Ipld::Link(*c));
    }
    if let Some(c) = prev_data {
        body_map.insert("prevData".to_string(), Ipld::Link(*c));
    }
    body_map.insert("rebase".to_string(), Ipld::Bool(false));
    body_map.insert("repo".to_string(), Ipld::String(did.to_string()));
    body_map.insert("rev".to_string(), Ipld::String(rev.to_string()));
    body_map.insert("seq".to_string(), Ipld::Integer(seq as i128));
    if let Some(s) = since {
        body_map.insert("since".to_string(), Ipld::String(s.to_string()));
    }
    body_map.insert("time".to_string(), Ipld::String(time.to_string()));
    body_map.insert("tooBig".to_string(), Ipld::Bool(false));

    let body_cbor = serde_ipld_dagcbor::to_vec(&Ipld::Map(body_map))
        .map_err(|e| RepoError::Cbor(e.to_string()))?;

    let mut frame = header_cbor;
    frame.extend_from_slice(&body_cbor);
    Ok(frame)
}

/// subscribeRepos の #identity フレームを生成する。
/// handle が確定したとき AppView に再検証を促すために送信する。
pub fn build_identity_frame(
    seq: i64,
    did: &str,
    handle: &str,
    time: &str,
) -> Result<Vec<u8>, RepoError> {
    let mut header_map: BTreeMap<String, Ipld> = BTreeMap::new();
    header_map.insert("op".to_string(), Ipld::Integer(1));
    header_map.insert("t".to_string(), Ipld::String("#identity".to_string()));
    let header_cbor = serde_ipld_dagcbor::to_vec(&Ipld::Map(header_map))
        .map_err(|e| RepoError::Cbor(e.to_string()))?;

    let mut body_map: BTreeMap<String, Ipld> = BTreeMap::new();
    body_map.insert("did".to_string(), Ipld::String(did.to_string()));
    body_map.insert("handle".to_string(), Ipld::String(handle.to_string()));
    body_map.insert("seq".to_string(), Ipld::Integer(seq as i128));
    body_map.insert("time".to_string(), Ipld::String(time.to_string()));
    let body_cbor = serde_ipld_dagcbor::to_vec(&Ipld::Map(body_map))
        .map_err(|e| RepoError::Cbor(e.to_string()))?;

    let mut frame = header_cbor;
    frame.extend_from_slice(&body_cbor);
    Ok(frame)
}

/// subscribeRepos の #account フレームを生成する。
/// `active=false, status="deleted"` でアカウント削除を AppView/Relay に通知する。
pub fn build_account_frame(
    seq: i64,
    did: &str,
    handle: &str,
    time: &str,
    active: bool,
    status: Option<&str>,
) -> Result<Vec<u8>, RepoError> {
    let mut header_map: BTreeMap<String, Ipld> = BTreeMap::new();
    header_map.insert("op".to_string(), Ipld::Integer(1));
    header_map.insert("t".to_string(), Ipld::String("#account".to_string()));
    let header_cbor = serde_ipld_dagcbor::to_vec(&Ipld::Map(header_map))
        .map_err(|e| RepoError::Cbor(e.to_string()))?;

    let mut body_map: BTreeMap<String, Ipld> = BTreeMap::new();
    body_map.insert("active".to_string(), Ipld::Bool(active));
    body_map.insert("did".to_string(), Ipld::String(did.to_string()));
    body_map.insert("handle".to_string(), Ipld::String(handle.to_string()));
    body_map.insert("seq".to_string(), Ipld::Integer(seq as i128));
    if let Some(s) = status {
        body_map.insert("status".to_string(), Ipld::String(s.to_string()));
    }
    body_map.insert("time".to_string(), Ipld::String(time.to_string()));
    let body_cbor = serde_ipld_dagcbor::to_vec(&Ipld::Map(body_map))
        .map_err(|e| RepoError::Cbor(e.to_string()))?;

    let mut frame = header_cbor;
    frame.extend_from_slice(&body_cbor);
    Ok(frame)
}

/// subscribeRepos の #sync フレームを生成する。リポジトリの最新の commit を、それまでの
/// commit の連なりと無関係に知らせる（`blocks` は commit ブロックだけを含み、ルートが
/// その commit の CAR）。Relay は以後の `#commit` の `since`/`prevData` をこの commit から
/// 検証する。
pub fn build_sync_frame(
    seq: i64,
    did: &str,
    rev: &str,
    car_bytes: &[u8],
    time: &str,
) -> Result<Vec<u8>, RepoError> {
    let mut header_map: BTreeMap<String, Ipld> = BTreeMap::new();
    header_map.insert("op".to_string(), Ipld::Integer(1));
    header_map.insert("t".to_string(), Ipld::String("#sync".to_string()));
    let header_cbor = serde_ipld_dagcbor::to_vec(&Ipld::Map(header_map))
        .map_err(|e| RepoError::Cbor(e.to_string()))?;

    let mut body_map: BTreeMap<String, Ipld> = BTreeMap::new();
    body_map.insert("blocks".to_string(), Ipld::Bytes(car_bytes.to_vec()));
    body_map.insert("did".to_string(), Ipld::String(did.to_string()));
    body_map.insert("rev".to_string(), Ipld::String(rev.to_string()));
    body_map.insert("seq".to_string(), Ipld::Integer(seq as i128));
    body_map.insert("time".to_string(), Ipld::String(time.to_string()));
    let body_cbor = serde_ipld_dagcbor::to_vec(&Ipld::Map(body_map))
        .map_err(|e| RepoError::Cbor(e.to_string()))?;

    let mut frame = header_cbor;
    frame.extend_from_slice(&body_cbor);
    Ok(frame)
}

/// subscribeRepos の #error フレームを生成する。
pub fn build_error_frame(name: &str, message: &str) -> Result<Vec<u8>, RepoError> {
    let mut header_map: BTreeMap<String, Ipld> = BTreeMap::new();
    header_map.insert("op".to_string(), Ipld::Integer(-1));
    header_map.insert("t".to_string(), Ipld::String("#error".to_string()));
    let header_cbor = serde_ipld_dagcbor::to_vec(&Ipld::Map(header_map))
        .map_err(|e| RepoError::Cbor(e.to_string()))?;

    let mut body_map: BTreeMap<String, Ipld> = BTreeMap::new();
    body_map.insert("message".to_string(), Ipld::String(message.to_string()));
    body_map.insert("name".to_string(), Ipld::String(name.to_string()));
    let body_cbor = serde_ipld_dagcbor::to_vec(&Ipld::Map(body_map))
        .map_err(|e| RepoError::Cbor(e.to_string()))?;

    let mut frame = header_cbor;
    frame.extend_from_slice(&body_cbor);
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_sha256_hexes_of_blob_cids_roundtrip() {
        let sha256 = "a".repeat(64);
        let cids = vec![
            cid_from_sha256_hex(&sha256).unwrap(),
            cid_from_dagcbor(b"\xa0"),
        ];
        // dag-cbor の CID も multihash は sha256 なので同じく hex になる
        let hexes = sha256_hexes_of_blob_cids(&cids);
        assert_eq!(hexes.len(), 2);
        assert_eq!(hexes[0], sha256);
    }

    #[test]
    fn test_generate_tid_length() {
        let tid = generate_tid();
        assert_eq!(tid.len(), 13);
    }

    #[test]
    fn test_generate_tid_alphabet() {
        let tid = generate_tid();
        let valid: std::collections::HashSet<char> =
            "234567abcdefghijklmnopqrstuvwxyz".chars().collect();
        assert!(
            tid.chars().all(|c| valid.contains(&c)),
            "TID に無効な文字: {}",
            tid
        );
    }

    #[test]
    fn test_cid_roundtrip() {
        let cbor = b"test data";
        let cid = cid_from_dagcbor(cbor);
        let s = cid_to_string(&cid);
        let parsed = cid_from_str(&s).unwrap();
        assert_eq!(cid, parsed);
    }

    #[test]
    fn test_encode_bsky_feed_post_deterministic() {
        let (cbor1, cid1) = encode_bsky_feed_post(FeedPostRecord {
            text: "hello",
            created_at_rfc3339: "2024-01-01T00:00:00.000Z",
            facets: vec![],
            embed: None,
            reply: None,
            lang: None,
            seiran_post: None,
            self_labels: vec![],
        })
        .unwrap();
        let (cbor2, cid2) = encode_bsky_feed_post(FeedPostRecord {
            text: "hello",
            created_at_rfc3339: "2024-01-01T00:00:00.000Z",
            facets: vec![],
            embed: None,
            reply: None,
            lang: None,
            seiran_post: None,
            self_labels: vec![],
        })
        .unwrap();
        assert_eq!(cbor1, cbor2);
        assert_eq!(cid1, cid2);
    }

    #[test]
    fn test_record_has_media_self_label() {
        let labeled = |val: &str| {
            serde_json::json!({
                "labels": {
                    "$type": "com.atproto.label.defs#selfLabels",
                    "values": [{"val": val}],
                }
            })
        };
        assert!(record_has_media_self_label(&labeled("sexual")));
        assert!(record_has_media_self_label(&labeled("graphic-media")));
        assert!(!record_has_media_self_label(&labeled(
            "!no-unauthenticated"
        )));
        assert!(!record_has_media_self_label(
            &serde_json::json!({"text": "hi"})
        ));
    }

    #[test]
    fn test_encode_bsky_feed_post_self_labels() {
        let record = |self_labels: Vec<String>| {
            let (cbor, _) = encode_bsky_feed_post(FeedPostRecord {
                text: "hello",
                created_at_rfc3339: "2024-01-01T00:00:00.000Z",
                facets: vec![],
                embed: None,
                reply: None,
                lang: None,
                seiran_post: None,
                self_labels,
            })
            .unwrap();
            let Ipld::Map(record) = serde_ipld_dagcbor::from_slice::<Ipld>(&cbor).unwrap() else {
                panic!("record must be map")
            };
            record
        };
        assert!(!record(vec![]).contains_key("labels"));

        let labeled = record(vec!["sexual".to_string()]);
        let Some(Ipld::Map(labels)) = labeled.get("labels") else {
            panic!("labels must be map")
        };
        assert_eq!(
            labels.get("$type"),
            Some(&Ipld::String(
                "com.atproto.label.defs#selfLabels".to_string()
            ))
        );
        let Some(Ipld::List(values)) = labels.get("values") else {
            panic!("values must be list")
        };
        let Some(Ipld::Map(first)) = values.first() else {
            panic!("value must be map")
        };
        assert_eq!(first.get("val"), Some(&Ipld::String("sexual".to_string())));
    }

    #[test]
    fn test_encode_bsky_actor_profile_self_labels_are_canonical() {
        let encode = |labels: &[&str]| {
            encode_bsky_actor_profile(
                "name",
                Some("bio"),
                None,
                None,
                None,
                labels,
                "2024-01-01T00:00:00.000Z",
            )
            .unwrap()
        };
        let (plain, _) = encode(&[]);
        assert!(!decode_dagcbor_to_json(&plain)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("labels"));

        let (cbor, cid) = encode(&["!no-unauthenticated"]);
        let json = decode_dagcbor_to_json(&cbor).unwrap();
        assert_eq!(json["labels"]["values"][0]["val"], "!no-unauthenticated");
        // 汎用エンコード（キーを canonical 順に並べ直す）と同じ CID になること
        let (_, generic_cid) = encode_generic_record(&json).unwrap();
        assert_eq!(cid, generic_cid);
    }

    #[test]
    fn test_encode_bsky_feed_post_lang_none_omits_langs_field() {
        let (cbor, _) = encode_bsky_feed_post(FeedPostRecord {
            text: "hello",
            created_at_rfc3339: "2024-01-01T00:00:00.000Z",
            facets: vec![],
            embed: None,
            reply: None,
            lang: None,
            seiran_post: None,
            self_labels: vec![],
        })
        .unwrap();
        let value: Ipld = serde_ipld_dagcbor::from_slice(&cbor).unwrap();
        let Ipld::Map(record) = value else {
            panic!("record must be map")
        };
        assert!(!record.contains_key("langs"));
    }

    #[test]
    fn test_encode_bsky_feed_post_lang_some_sets_single_element_langs() {
        let (cbor, _) = encode_bsky_feed_post(FeedPostRecord {
            text: "hello",
            created_at_rfc3339: "2024-01-01T00:00:00.000Z",
            facets: vec![],
            embed: None,
            reply: None,
            lang: Some("ja".to_string()),
            seiran_post: None,
            self_labels: vec![],
        })
        .unwrap();
        let value: Ipld = serde_ipld_dagcbor::from_slice(&cbor).unwrap();
        let Ipld::Map(record) = value else {
            panic!("record must be map")
        };
        assert_eq!(
            record.get("langs"),
            Some(&Ipld::List(vec![Ipld::String("ja".to_string())]))
        );
    }

    #[test]
    fn test_encode_bsky_feed_post_embeds_seiran_post() {
        let seiran_post = crate::seiran_post::SeiranPost {
            history: Vec::new(),
            body: "hello".to_string(),
            poll: None,
            emoji_map: serde_json::json!({}),
            language: Some("ja".to_string()),
            link_cards: vec![],
            visibility: "public".to_string(),
            attachments: vec![],
            content_warning: None,
            counterpart_post_id: Some("https://seiran.example/notes/42".to_string()),
            counterpart_author_id: "https://seiran.example/users/alice".to_string(),
        };
        let (cbor, _) = encode_bsky_feed_post(FeedPostRecord {
            text: "hello",
            created_at_rfc3339: "2024-01-01T00:00:00.000Z",
            facets: vec![],
            embed: None,
            reply: None,
            lang: None,
            seiran_post: Some(seiran_post),
            self_labels: vec![],
        })
        .unwrap();
        let value: Ipld = serde_ipld_dagcbor::from_slice(&cbor).unwrap();
        let Ipld::Map(record) = value else {
            panic!("record must be map")
        };
        let Some(Ipld::Map(sp)) = record.get("seiranPost") else {
            panic!("seiranPost must be map")
        };
        assert_eq!(
            sp.get("counterpartAuthorId"),
            Some(&Ipld::String(
                "https://seiran.example/users/alice".to_string()
            ))
        );
        assert_eq!(
            sp.get("counterpartPostId"),
            Some(&Ipld::String("https://seiran.example/notes/42".to_string()))
        );
    }

    #[test]
    fn test_encode_bsky_feed_post_omits_seiran_post_when_none() {
        let (cbor, _) = encode_bsky_feed_post(FeedPostRecord {
            text: "hello",
            created_at_rfc3339: "2024-01-01T00:00:00.000Z",
            facets: vec![],
            embed: None,
            reply: None,
            lang: None,
            seiran_post: None,
            self_labels: vec![],
        })
        .unwrap();
        let value: Ipld = serde_ipld_dagcbor::from_slice(&cbor).unwrap();
        let Ipld::Map(record) = value else {
            panic!("record must be map")
        };
        assert!(!record.contains_key("seiranPost"));
    }

    #[test]
    fn test_external_embed_contains_metadata_and_thumbnail() {
        let thumb = BskyImage {
            sha256_hex: "00".repeat(32),
            mime_type: "image/webp".to_string(),
            size: 123,
            width: 100,
            height: 100,
            alt: String::new(),
        };
        let (cbor, _) = encode_bsky_feed_post(FeedPostRecord {
            text: "🔁",
            created_at_rfc3339: "2024-01-01T00:00:00.000Z",
            facets: vec![],
            embed: Some(BskyEmbed::External {
                url: "https://fedi.example/@alice/1".to_string(),
                title: "Alice (@alice@fedi.example)".to_string(),
                description: "元投稿本文".to_string(),
                thumb: Some(thumb),
            }),
            reply: None,
            lang: None,
            seiran_post: None,
            self_labels: vec![],
        })
        .unwrap();
        let value: Ipld = serde_ipld_dagcbor::from_slice(&cbor).unwrap();
        let Ipld::Map(record) = value else {
            panic!("record must be map")
        };
        let Some(Ipld::Map(embed)) = record.get("embed") else {
            panic!("embed must be map")
        };
        let Some(Ipld::Map(external)) = embed.get("external") else {
            panic!("external must be map")
        };
        assert_eq!(
            external.get("title"),
            Some(&Ipld::String("Alice (@alice@fedi.example)".to_string()))
        );
        assert_eq!(
            external.get("description"),
            Some(&Ipld::String("元投稿本文".to_string()))
        );
        assert!(matches!(external.get("thumb"), Some(Ipld::Map(_))));
    }

    #[test]
    fn test_record_with_media_embed_contains_record_and_media() {
        let image = BskyImage {
            sha256_hex: "11".repeat(32),
            mime_type: "image/jpeg".to_string(),
            size: 456,
            width: 800,
            height: 600,
            alt: String::new(),
        };
        let (cbor, _) = encode_bsky_feed_post(FeedPostRecord {
            text: "引用+画像",
            created_at_rfc3339: "2024-01-01T00:00:00.000Z",
            facets: vec![],
            embed: Some(BskyEmbed::RecordWithMedia {
                uri: "at://did:plc:abc/app.bsky.feed.post/xyz".to_string(),
                cid: "bafyreidummycid".to_string(),
                media: Box::new(BskyEmbed::Images(vec![image])),
            }),
            reply: None,
            lang: None,
            seiran_post: None,
            self_labels: vec![],
        })
        .unwrap();
        let value: Ipld = serde_ipld_dagcbor::from_slice(&cbor).unwrap();
        let Ipld::Map(record) = value else {
            panic!("record must be map")
        };
        let Some(Ipld::Map(embed)) = record.get("embed") else {
            panic!("embed must be map")
        };
        assert_eq!(
            embed.get("$type"),
            Some(&Ipld::String("app.bsky.embed.recordWithMedia".to_string()))
        );
        let Some(Ipld::Map(media)) = embed.get("media") else {
            panic!("media must be map")
        };
        assert_eq!(
            media.get("$type"),
            Some(&Ipld::String("app.bsky.embed.images".to_string()))
        );
        assert!(matches!(media.get("images"), Some(Ipld::List(_))));
        let Some(Ipld::Map(record_ref)) = embed.get("record") else {
            panic!("record must be map")
        };
        assert_eq!(
            record_ref.get("$type"),
            Some(&Ipld::String("app.bsky.embed.record".to_string()))
        );
        let Some(Ipld::Map(inner)) = record_ref.get("record") else {
            panic!("record.record must be map")
        };
        assert_eq!(
            inner.get("uri"),
            Some(&Ipld::String(
                "at://did:plc:abc/app.bsky.feed.post/xyz".to_string()
            ))
        );
    }

    #[test]
    fn test_record_with_media_rejects_non_media_inner_embed() {
        let result = encode_bsky_feed_post(FeedPostRecord {
            text: "不正な組み合わせ",
            created_at_rfc3339: "2024-01-01T00:00:00.000Z",
            facets: vec![],
            embed: Some(BskyEmbed::RecordWithMedia {
                uri: "at://did:plc:abc/app.bsky.feed.post/xyz".to_string(),
                cid: "bafyreidummycid".to_string(),
                media: Box::new(BskyEmbed::Record {
                    uri: "at://did:plc:def/app.bsky.feed.post/other".to_string(),
                    cid: "bafyreiothercid".to_string(),
                }),
            }),
            reply: None,
            lang: None,
            seiran_post: None,
            self_labels: vec![],
        });
        assert!(result.is_err());
    }

    #[test]
    fn test_build_mst_empty() {
        let (root, blocks) = build_mst(&[]).unwrap();
        assert!(!blocks.is_empty());
        assert_eq!(blocks[0].0, root);
    }

    #[test]
    fn test_build_mst_single_entry() {
        let (_, cid) = encode_bsky_feed_post(FeedPostRecord {
            text: "hi",
            created_at_rfc3339: "2024-01-01T00:00:00.000Z",
            facets: vec![],
            embed: None,
            reply: None,
            lang: None,
            seiran_post: None,
            self_labels: vec![],
        })
        .unwrap();
        let entries = vec![("app.bsky.feed.post/test123".to_string(), cid)];
        let result = build_mst(&entries);
        assert!(result.is_ok());
    }

    #[test]
    fn test_encode_bsky_feed_like_with_emoji() {
        let (cbor, cid) = encode_bsky_feed_like(
            "at://did:plc:abc/app.bsky.feed.post/xyz",
            "bafyreidummycid",
            "2024-01-01T00:00:00.000Z",
            Some("👍"),
            1,
        )
        .unwrap();
        assert!(!cbor.is_empty());
        assert_eq!(cid_from_dagcbor(&cbor), cid);
    }

    #[test]
    fn test_encode_bsky_feed_like_without_emoji_omits_field() {
        let (with_emoji, _) = encode_bsky_feed_like(
            "at://a/b/c",
            "cid1",
            "2024-01-01T00:00:00.000Z",
            Some("❤"),
            1,
        )
        .unwrap();
        let (without_emoji, _) =
            encode_bsky_feed_like("at://a/b/c", "cid1", "2024-01-01T00:00:00.000Z", None, 2)
                .unwrap();
        assert_ne!(
            with_emoji, without_emoji,
            "emoji フィールドの有無で CBOR が変わらないのはおかしい"
        );
    }
}
