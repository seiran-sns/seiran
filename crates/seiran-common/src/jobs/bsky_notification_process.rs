//! AppView の通知一覧で見つけた、ローカルユーザーへの働きかけの処理
//! （`Job::BskyNotificationProcess`）。積むのは `seiran-atp-repo::bsky_notification_poll`。

use std::sync::Arc;

use serde_json::Value as JsonValue;

use crate::atp::inbound::{
    self, Announce, InboundDeps, InboundSubjectRecord, LikeExtras, NotifiedPost, Received,
};
use crate::queue::worker::JobContext;

pub struct Notified {
    pub author_did: String,
    pub at_uri: String,
    pub cid: String,
    pub record: JsonValue,
    pub silent: bool,
}

pub async fn handle(notified: Notified, ctx: Arc<JobContext>) -> Result<(), String> {
    let Some(inbox) = &ctx.inbox else {
        tracing::warn!(
            "[BskyNotificationProcess] InboxContext未設定のためスキップ: {}",
            notified.at_uri
        );
        return Ok(());
    };
    let received = process(
        InboundDeps {
            pool: &inbox.db_pool,
            job_queue: &ctx.queue,
            http: ctx.ap_client.http.as_ref(),
            stream_hub: &inbox.stream_hub,
        },
        &notified,
    )
    .await?;
    // 取り込んだ件数を数えられるよう、1件ごとに結果を残す。
    let result = match received {
        Received::Saved => "保存",
        Received::Known => "保存済み",
        Received::Ignored(reason) => reason,
    };
    tracing::info!(
        "[BskyNotificationProcess] 結果={} 種別={} 通知={} {}",
        result,
        collection_of(&notified.at_uri),
        if notified.silent {
            "しない"
        } else {
            "する"
        },
        notified.at_uri
    );
    Ok(())
}

/// AT URI のコレクション（`app.bsky.feed.like` 等）。
fn collection_of(at_uri: &str) -> &str {
    at_uri.split('/').nth(3).unwrap_or_default()
}

/// レコードの種類（AT URI のコレクション）ごとに、受け取りの処理へ渡す。
pub async fn process(deps: InboundDeps<'_>, notified: &Notified) -> Result<Received, String> {
    let announce = if notified.silent {
        Announce::Silent
    } else {
        Announce::Yes
    };
    let collection = collection_of(&notified.at_uri);
    if collection == "app.bsky.feed.post" {
        return inbound::receive_notified_post(
            deps,
            &NotifiedPost {
                did: &notified.author_did,
                at_uri: &notified.at_uri,
                cid: &notified.cid,
                record: &notified.record,
            },
            announce,
        )
        .await;
    }
    let Some(subject_uri) = inbound::subject_uri_of(&notified.record) else {
        return Ok(Received::Ignored("読めないレコード"));
    };
    let subject = InboundSubjectRecord {
        did: &notified.author_did,
        at_uri: &notified.at_uri,
        subject_uri: &subject_uri,
    };
    match collection {
        "app.bsky.feed.like" => {
            let extras = LikeExtras::from_record(&notified.record);
            inbound::receive_notified_like(deps, &subject, &extras, announce).await
        }
        "app.bsky.feed.repost" => {
            let created_at = inbound::created_at_of(&notified.record);
            inbound::receive_notified_repost(deps, &subject, created_at, announce).await
        }
        _ => Ok(Received::Ignored("対象外の種類")),
    }
}
