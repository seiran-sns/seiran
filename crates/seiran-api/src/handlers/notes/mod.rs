//! ノート（投稿）関連ハンドラ。
//!
//! - `dto`: リクエスト/レスポンス型と DB 行 → レスポンスの素朴な変換
//! - `queries`: 複数ポストへの添付・リアクション・リポスト状態の一括解決（読み取り集約）
//! - `delivery`: Fedi（AP）/ Bsky（ATP）への配送オーケストレーション
//! - `validation`: 本文長・添付件数・リアクション内容の検証
//! - `creation`: 投稿作成（通常投稿・リポスト）のオーケストレーション
//! - `timelines`: home/local/social/global タイムライン取得
//! - `retrieval`: 単一ノート・スレッド文脈・返信一覧の取得（AP直接取得含む）
//! - `deletion`: 投稿・リポストの削除
//! - `edit`: 自分の投稿の編集
//! - `reactions`: リアクション（作成・削除・集計）とリポスト一覧
//! - `pins`: プロフィールへのピン留め
//! - `poll`: アンケート投票
//! - `profile_material`: Bskyピン留め投稿・ATPプロフィール項目の取得（プロフィール表示用）
//!
//! このファイル（`mod.rs`）自体は各サブモジュールの宣言・再エクスポートと、
//! 全サブモジュールで共有する `use` のみを持つ。

pub mod creation;
pub mod deletion;
pub mod delivery;
pub mod dto;
pub mod edit;
pub mod frequent_ranking;
pub mod pins;
pub mod poll;
pub mod profile_material;
pub mod queries;
pub mod reactions;
pub mod retrieval;
pub mod timelines;
pub mod validation;

pub use creation::create_note;
pub use deletion::{delete_note, delete_repost};
pub use dto::to_note_response;
pub use dto::{to_reaction_event_response, ProfileFeedItem, ReactionEventResponse};
pub use dto::{AttachmentResponse, LinkCardResponse, NoteResponse, ReactRequest, ReactionSummary};
pub use edit::{edit_note, edit_source};
pub use pins::{pin_note, unpin_note};
pub use poll::vote_poll;
pub use profile_material::resolve_bsky_pinned_post;
pub(crate) use profile_material::{fetch_atp_profile_material, recommit_bsky_profile};
pub use queries::{
    attach_poll_votes, attach_relationship_flags, attach_remote_instance_info,
    attach_reply_quote_gates, build_instance_cache, build_note_responses, embed_quotes,
    embed_renotes, enqueue_stale_poll_fetches, fetch_attachments_map, fetch_dm_bsky_reactions_map,
    fetch_link_cards_map, fetch_reactions_map, resolve_mention_facets_in_place,
};
pub use reactions::{
    create_reaction, delete_reaction, frequent_reactions, note_reposts, reaction_actors,
};
pub use retrieval::{
    get_announce_redirect, get_note, get_note_ap, note_context, note_replies, note_versions,
    resolve_note_reference,
};
pub use timelines::{global_timeline, home_timeline, local_timeline, social_timeline};
pub use validation::BSKY_MAX_TEXT_GRAPHEMES;

use std::collections::HashMap;
use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    response::{IntoResponse, Response},
    Json,
};

use seiran_common::repository::{
    extract_shortcode_candidates, with_poll_option_names, Actor, InsertFullParams,
    InsertRepostParams, NotificationKind, TimelinePost,
};
use seiran_common::streaming::broadcast_poll_update;
use seiran_common::{
    ap::fetch_ap_history_raw,
    generate_snowflake_id,
    mention::{convert_mentions_for_bsky, extract_local_mention_actor_ids},
    ApDeliveryKind, PrevApReaction,
};

use crate::error::ApiError;
use crate::interaction_cooldown::{cooldown_error, CooldownKey};
use crate::middleware::{AuthedUser, MaybeAuthedUser};
use crate::AppState;

use dto::{
    CreateNoteRequest, NoteContextResponse, NoteRepliesResponse, NoteUserInfo, TimelineQuery,
};
