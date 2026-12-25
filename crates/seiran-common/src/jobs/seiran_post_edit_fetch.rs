//! 他 seiran の投稿の編集の反映（`Job::SeiranPostEditFetch`）。
//!
//! ATP のレコードの`text`は Bluesky 向けに書き換えた本文（CW 付きなら警告文）で、`seiranPost`は
//! 編集前のまま残る（変えると AppView が編集ごと却下する）。編集後の本文と履歴は、元サーバーの
//! Note が持つ`seiranPost`からだけ得られる。

use std::sync::Arc;

use crate::jobs::inbound_activity_process::deny::passive_reference_allowed;
use crate::jobs::inbound_activity_process::reference::system_signing_key;
use crate::jobs::inbound_activity_process::update::apply_seiran_note_edit;
use crate::queue::worker::{InboxContext, JobContext};
use crate::repository::bsky_ingest;
use crate::seiran_post::SeiranPost;

pub async fn handle(at_uri: String, ctx: Arc<JobContext>) -> Result<(), String> {
    let Some(inbox) = &ctx.inbox else {
        tracing::warn!("[SeiranPostEditFetch] InboxContext未設定のためスキップ: {at_uri}");
        return Ok(());
    };
    let Some(origin) = bsky_ingest::seiran_origin_by_at_uri(&inbox.db_pool, &at_uri)
        .await
        .map_err(|e| format!("投稿検索失敗: {e}"))?
    else {
        return Ok(());
    };
    match fetch_edited_note(&ctx, inbox, &origin.ap_uri, &at_uri).await? {
        Some((note, seiran_post)) => {
            apply_seiran_note_edit(&note, &seiran_post, origin.post_id, inbox).await
        }
        None => Ok(()),
    }
}

/// 他 seiran の投稿`at_uri`の、編集後の Note と`seiranPost`を元サーバーから取る。消失・受信拒否・
/// 相互に対応していない場合は`None`。取得の失敗と、まだ編集が現れていない場合は`Err`。
pub(crate) async fn fetch_edited_note(
    ctx: &JobContext,
    inbox: &InboxContext,
    ap_uri: &str,
    at_uri: &str,
) -> Result<Option<(serde_json::Value, SeiranPost)>, String> {
    if !passive_reference_allowed(ap_uri, inbox).await? {
        return Ok(None);
    }

    let signing_key = system_signing_key(inbox);
    let note = match ctx
        .ap_client
        .fetch_object(ap_uri, (&signing_key.0, &signing_key.1))
        .await
    {
        Ok(note) => note,
        Err(crate::ap::ApError::Gone(detail)) => {
            tracing::info!(
                "[SeiranPostEditFetch] 元投稿が消失（諦めます） at_uri={at_uri}: {detail}"
            );
            return Ok(None);
        }
        Err(e) => return Err(format!("元投稿の取得失敗: {e}")),
    };
    let Some(seiran_post) = verified_seiran_post(&note, ap_uri, at_uri) else {
        tracing::warn!(
            "[SeiranPostEditFetch] 元投稿と相互に対応していないため無視: at_uri={at_uri} ap_uri={ap_uri}"
        );
        return Ok(None);
    };
    if note["updated"].as_str().is_none() {
        return Err(format!("元投稿にまだ編集が現れていません: {at_uri}"));
    }
    Ok(Some((note, seiran_post)))
}

/// `note`が`ap_uri`の Note で、`at_uri`の投稿（とその投稿者の DID）を自分の相手と申告していれば、
/// その`seiranPost`を返す。
///
/// `ap_uri`は ATP 側の自己申告なので、Note 側からも申告し返されていなければ、他人の投稿の本文で
/// 上書きさせることができてしまう。
fn verified_seiran_post(
    note: &serde_json::Value,
    ap_uri: &str,
    at_uri: &str,
) -> Option<SeiranPost> {
    let did = at_uri.strip_prefix("at://")?.split('/').next()?;
    let host = |uri: &str| {
        reqwest::Url::parse(uri)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
    };
    let same_host = host(note["attributedTo"].as_str()?)? == host(ap_uri)?;
    if note["id"].as_str() != Some(ap_uri) || !same_host {
        return None;
    }
    SeiranPost::extract(note).filter(|sp| {
        sp.counterpart_post_id.as_deref() == Some(at_uri) && sp.counterpart_author_id == did
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const AP: &str = "https://seiran.example/notes/1";
    const AT: &str = "at://did:plc:alice/app.bsky.feed.post/abc";

    fn note() -> serde_json::Value {
        serde_json::json!({
            "id": AP,
            "attributedTo": "https://seiran.example/users/alice",
            "seiranPost": {
                "body": "編集後", "emojiMap": {}, "linkCards": [], "visibility": "public",
                "attachments": [], "counterpartPostId": AT,
                "counterpartAuthorId": "did:plc:alice",
                "history": [{"body": "編集前", "writtenAt": "2026-12-20T00:00:00Z"}],
            },
        })
    }

    #[test]
    fn accepts_only_mutually_claimed_notes() {
        let sp = verified_seiran_post(&note(), AP, AT).unwrap();
        assert_eq!(sp.history[0].body, "編集前");

        for (pointer, value) in [
            ("/id", "https://seiran.example/notes/2"),
            ("/attributedTo", "https://other.example/users/alice"),
            (
                "/seiranPost/counterpartPostId",
                "at://did:plc:alice/app.bsky.feed.post/xyz",
            ),
            ("/seiranPost/counterpartAuthorId", "did:plc:mallory"),
        ] {
            let mut forged = note();
            *forged.pointer_mut(pointer).unwrap() = value.into();
            assert!(verified_seiran_post(&forged, AP, AT).is_none(), "{pointer}");
        }
    }
}
