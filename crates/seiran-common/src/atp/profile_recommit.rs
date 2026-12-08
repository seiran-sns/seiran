//! ATP プロフィール（`app.bsky.actor.profile`）の再コミット。
//!
//! 表示名・自己紹介・画像・ピン留め・ラベルをすべて DB から読み直してコミットする。
//! API（設定・ピン留め）と、アバター・バナーの変換版が完了したときの
//! `Job::BskyImageVariant` が共有する。

use crate::atp::service::{AtpCommitService, ProfileCommit};
use crate::repository::{PinnedPostsRepository, PostRepository};

/// 現在のピン留め状態から、Bsky プロフィールへ反映すべき最新1件の strongRef（uri, cid）を解決する。
/// ピン留めが無い、または最新のピン留め投稿が Bsky に存在しない（`at_uri` が無い）場合は `None`。
pub async fn resolve_bsky_pinned_post(
    pinned_posts: &dyn PinnedPostsRepository,
    posts: &dyn PostRepository,
    actor_id: i64,
) -> Option<(String, String)> {
    let latest_id = match pinned_posts.list_by_actor(actor_id).await {
        Ok(ids) => ids.into_iter().next()?,
        Err(e) => {
            tracing::error!("[pinned] list_by_actor 失敗: {}", e);
            return None;
        }
    };
    match posts.find_delivery_meta(latest_id).await {
        // Bsky はプロトコル上 followers_only を表現できず、pinnedPost として同期すると
        // Bsky上では誰でも見える形で公開されてしまう。direct も同様に厳格扱いし同期しない。
        Ok(Some(meta)) if meta.visibility == "followers_only" || meta.visibility == "direct" => {
            None
        }
        Ok(Some(meta)) => match (meta.at_uri, meta.at_cid) {
            (Some(uri), Some(cid)) => Some((uri, cid)),
            _ => None,
        },
        _ => None,
    }
}

/// ATP プロフィール再コミットの材料（表示名・bio・avatar と banner の blob 参照）。
pub type AtpProfileMaterial = (
    String,
    Option<String>,
    Option<(String, String, i64)>,
    Option<(String, String, i64)>,
);

/// ATP プロフィール再コミットに必要な現在の display_name/bio/avatar・banner blob 情報を取得する。
pub async fn fetch_atp_profile_material(
    pool: &sqlx::PgPool,
    actor_id: i64,
) -> Result<AtpProfileMaterial, sqlx::Error> {
    let row = crate::repository::actor::atp_profile_material(pool, actor_id).await?;
    let username = row.username;
    let display_name = row.display_name;
    let bio = row.bio;
    let profile_fields = row.profile_fields;
    let (avatar_sha256, avatar_mime_type, avatar_size) =
        (row.avatar_sha256, row.avatar_mime_type, row.avatar_size);
    // 未設定なら決定論的な自動生成アイコンを ATP blob 参照として補う（AP 側の
    // `resolve_avatar_url` に相当する ATP 版。ATP の `avatar` は URL ではなく実在する
    // blob の CID 参照を要求するため、生成 PNG のハッシュをそのまま blob 参照として使う。
    // `xrpc_get_blob` 側が同じ関数で再生成した PNG の CID と突き合わせて返す）。
    let avatar_media = match (avatar_sha256, avatar_mime_type, avatar_size) {
        (Some(s), Some(m), Some(sz)) => Some((s, m, sz)),
        _ => {
            let (sha256_hex, mime, size) = crate::avatar::fallback_avatar_atp_blob(actor_id);
            Some((sha256_hex, mime.to_string(), size))
        }
    };
    let (banner_sha256, banner_mime_type, banner_size) =
        (row.banner_sha256, row.banner_mime_type, row.banner_size);
    let banner_media = match (banner_sha256, banner_mime_type, banner_size) {
        (Some(s), Some(m), Some(sz)) => Some((s, m, sz)),
        _ => None,
    };
    let bio_with_fields = append_profile_fields_to_bio(bio, &profile_fields);
    Ok((
        display_name.unwrap_or(username),
        bio_with_fields,
        avatar_media,
        banner_media,
    ))
}

/// Bsky プロフィールを今の値で再コミットする。失敗してもログのみ
/// （呼び出し元の変更自体は成功済みのため伝播しない）。
pub async fn recommit_bsky_profile(
    pool: &sqlx::PgPool,
    atp_service: &AtpCommitService,
    pinned_posts: &dyn PinnedPostsRepository,
    posts: &dyn PostRepository,
    actor_id: i64,
) {
    let pinned_post = resolve_bsky_pinned_post(pinned_posts, posts, actor_id).await;
    let (display_name, bio, avatar_media, banner_media) =
        match fetch_atp_profile_material(pool, actor_id).await {
            Ok(m) => m,
            Err(e) => {
                tracing::error!("[profile] プロフィール材料取得失敗: {}", e);
                return;
            }
        };
    if let Err(e) = atp_service
        .commit_profile(
            actor_id,
            &ProfileCommit {
                display_name: &display_name,
                description: bio.as_deref(),
                avatar_media,
                banner_media,
                pinned_post,
            },
            chrono::Utc::now(),
        )
        .await
    {
        tracing::error!("[profile] ATP プロフィール再コミット失敗: {}", e);
    }
}

/// bio の末尾にプロフィールのキーバリュー項目を整形して追記する（#62）。Bsky は構造化された
/// プロフィール欄を持たず自己紹介文（`description`）のみのため、
/// `ラベル: 値` の行をリスト形式で bio の後ろに追記してフォールバック表示する。
/// 項目が無ければ bio をそのまま返す。
fn append_profile_fields_to_bio(
    bio: Option<String>,
    profile_fields: &serde_json::Value,
) -> Option<String> {
    let fields: Vec<(String, String)> = profile_fields
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|f| {
                    let name = f.get("name")?.as_str()?.to_string();
                    let value = f.get("value")?.as_str()?.to_string();
                    Some((name, value))
                })
                .collect()
        })
        .unwrap_or_default();
    if fields.is_empty() {
        return bio;
    }
    let list = fields
        .iter()
        .map(|(name, value)| format!("{}: {}", name, value))
        .collect::<Vec<_>>()
        .join("\n");
    match bio {
        Some(b) if !b.trim().is_empty() => Some(format!("{}\n\n{}", b, list)),
        _ => Some(list),
    }
}
