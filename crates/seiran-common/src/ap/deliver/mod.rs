//! ActivityPub 投稿配送モジュール
//!
//! ローカルユーザーのアクティビティ（Create/Announce/Undo/Update/Delete/リアクション）を
//! AP フォロワーの inbox へ HTTP Signatures 付きで配送する。
//!
//! # 構成（how/what 分離）
//! - `infra`: inbox 解決・並列 fan-out（配送の共通機構、how）
//! - `activity`: アクティビティ JSON の組み立て（DB・ネットワーク非依存の純関数、what）
//! - `note` / `announce` / `actor` / `reaction`: 種別ごとの配送オーケストレーション（how）
//! - `note_object`: ローカル投稿の Note オブジェクトを DB から組み立てる唯一の場所
//!   （Create/Update/DM 配送と `GET /notes/:id` で共有）
//! - `text`: 本文の HTML 変換（プレーンテキスト/メンション → HTML）

mod activity;
mod actor;
mod announce;
mod follow_response;
mod infra;
mod note;
mod note_object;
mod reaction;
mod text;

pub use activity::{
    append_emoji_tags, build_seiran_post_for_basis, fetch_post_activity_basis, PastVersions,
    PostActivityBasis,
};
pub use actor::{deliver_delete_actor, deliver_update_actor};
pub use announce::{deliver_ap_announce, deliver_undo_announce};
pub use follow_response::{
    build_follow_response_activity, deliver_follow_response, enqueue_follow_response,
    FollowResponse, FollowResponseKind,
};
pub use note::{
    deliver_delete_note, deliver_direct_message_to_ap, deliver_note_edit,
    deliver_post_to_ap_followers, deliver_seiranpost_update,
};
pub use note_object::{
    ap_quote_from_meta, build_local_note, classify_post, find_delivery_meta_with_bridge,
    local_note_create_activity, redirect_bridge_post_meta, with_bridge_delivery_targets, ApQuote,
    LocalNote, PostOrigin,
};
pub use reaction::{deliver_ap_poll_vote, deliver_ap_reaction, deliver_ap_undo_reaction};
pub use text::{at_uri_to_bsky_app_url, plain_to_html, plain_to_html_with_mentions};

/// AP 配送の送信者（ローカルアクター）と、配送に使う共有資源。全配送関数に共通して渡す
/// 引数の束。
#[derive(Clone, Copy)]
pub struct ApSender<'a> {
    pub ap_client: &'a ApClient,
    pub db: &'a PgPool,
    /// 送信者（ローカルアクター）の`actors.id`。
    pub actor_id: i64,
    pub local_domain: &'a str,
    /// HTTP Signatures の署名に使う秘密鍵（PEM）。
    pub private_key_pem: &'a str,
}

use futures_util::stream::{self, StreamExt};
use sqlx::{PgPool, Row};

use super::client::{ApClient, ApError};
