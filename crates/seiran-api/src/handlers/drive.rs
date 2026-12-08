use axum::{
    extract::{Multipart, Path, State},
    http::HeaderMap,
    response::{Html, IntoResponse},
    Json,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use seiran_common::traits::BskyImageKind;
use seiran_common::{
    atp::sign_service_auth_jwt,
    convert_audio_to_gray_video, ext_for_mime_type, faststart_video, generate_snowflake_id,
    is_allowed_video_or_audio_mime, is_faststart_eligible_mime, prepare_image,
    probe_video_or_audio,
    queue::worker::priority,
    repository::{Actor, CreateMediaFile, MediaFile},
    select_provider, sniff_mime_type, ImagePipeline, Job, MediaKind, S3StorageClient,
    SelectorError, StorageProviderRepository,
};

use crate::{
    error::ApiError,
    handlers::media_store,
    middleware::auth::{extract_auth, AuthUser},
    AppState,
};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFileResponse {
    pub id: String,
    pub url: String,
    pub sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blurhash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    pub size: i64,
    pub mime_type: String,
    pub is_reused: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumbnail_url: Option<String>,
    // 以下、Misskeyワイヤー互換用（misskey_dart `DriveFile.fromJson` の必須フィールド）。
    // seiranのフロントエンドは使わないが、Misskeyクライアント（Aria等）のJSONデコードが
    // これらの欠落でnullキャスト例外を起こすため必須。
    pub created_at: DateTime<Utc>,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub md5: String,
    pub is_sensitive: bool,
    pub properties: DriveFileProperties,
    /// アニメーション画像（GIF/APNG/WebPアニメ）由来かどうか。Bsky embed選択（#227）で
    /// 投稿フォームが「静止画」「アニメGIF」のラジオボタン項目を分けるために使う。
    pub is_animated_image: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveFileProperties {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

/// POST /api/drive/files/create
///
/// multipart/form-data フィールド:
///   - `file`      : 画像バイナリ（必須）
///   - `media_type`: "avatar" | "banner" | "emoji" | "post" | "login_background"（省略時は "post"）
///     "login_background"（#243、管理画面のログイン画面背景設定）のみ動画・音声も許可する
///     （画像扱いの他種別と異なり、`create_video_or_audio_file`へフォールバックできる）。
///
/// アクティブなストレージプロバイダーが設定されていない場合は 503 を返す。
/// ストレージプロバイダーの容量上限を超過する場合は 507 `STORAGE_QUOTA_EXCEEDED` を返す。
pub async fn create_drive_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Json<DriveFileResponse>, ApiError> {
    // multipart フィールドを収集
    let mut file_bytes: Option<Vec<u8>> = None;
    let mut filename_from_file_field: Option<String> = None;
    let mut filename_from_name_field: Option<String> = None;
    let mut media_type_str = "post".to_owned();
    let mut deliver_to_bsky = true;
    let mut is_sensitive: Option<bool> = None;
    let mut token_field: Option<String> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?
    {
        match field.name() {
            Some("file") => {
                filename_from_file_field = field.file_name().map(|s| s.to_owned());
                let data = field
                    .bytes()
                    .await
                    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
                file_bytes = Some(data.to_vec());
            }
            Some("media_type") => {
                media_type_str = field
                    .text()
                    .await
                    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
            }
            Some("deliver_to_bsky") => {
                let v = field
                    .text()
                    .await
                    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
                deliver_to_bsky = v != "false";
            }
            // Misskey 本家の`DriveFilesCreateRequest.isSensitive`（ドライブ上の NSFW 指定）。
            Some("isSensitive") => {
                let v = field
                    .text()
                    .await
                    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
                is_sensitive = Some(v == "true");
            }
            // Misskeyクライアント（Aria等）はアクセストークンをAuthorizationヘッダーではなく
            // multipartの`i`フィールドとして送ってくる（misskey_dart postWithBinary仕様）。
            // JSON/クエリ用のmisskey_auth_bridgeはmultipartボディを素通りするため、ここで拾う。
            Some("i") => {
                let v = field
                    .text()
                    .await
                    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
                if !v.is_empty() {
                    token_field = Some(v);
                }
            }
            // Misskey本家の`DriveFilesCreateRequest.name`。misskey_dartの`postWithBinary`は
            // file添付にContent-Dispositionのfilenameを付与せず、代わりにこの独立した
            // テキストフィールドでファイル名を送る（`createAsBinary`がfileName引数を渡さない
            // ため）。file添付側のfilename属性より優先する。
            Some("name") => {
                let v = field
                    .text()
                    .await
                    .map_err(|e| ApiError::BadRequest(e.to_string()))?;
                if !v.is_empty() {
                    filename_from_name_field = Some(v);
                }
            }
            _ => {}
        }
    }

    let original_filename = filename_from_name_field.or(filename_from_file_field);

    let auth = match extract_auth(
        &headers,
        &state.local_auth,
        state.app_tokens.as_ref(),
        state.users.as_ref(),
    )
    .await
    {
        Ok(auth) => auth,
        Err(err) => {
            let token = token_field.ok_or(err)?;
            let verified = state
                .local_auth
                .verify_token_ignoring_exp(&token)
                .map_err(|_| ApiError::Unauthorized("トークンが無効です"))?;
            AuthUser {
                user_id: verified.user_id,
                email: verified.email,
            }
        }
    };

    let raw_bytes =
        file_bytes.ok_or_else(|| ApiError::BadRequest("ファイルが含まれていません".to_owned()))?;
    let Json(mut file) = store_uploaded_file(
        &state,
        &auth,
        UploadedFile {
            bytes: raw_bytes,
            media_type: &media_type_str,
            deliver_to_bsky,
            original_filename,
        },
    )
    .await?;
    // 投稿の作成で添付ごとの指定が送られなかったときにだけ読む預け先へ、指定どおりに
    // 付ける・外す（`media_file::set_drive_sensitive`）。
    if let Some(is_sensitive) = is_sensitive {
        let media_file_id: i64 = file
            .id
            .parse()
            .map_err(|_| ApiError::Internal("ファイル ID が不正です".to_owned()))?;
        let actor = state
            .actors
            .find_local_by_user_id(auth.user_id)
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?
            .ok_or_else(|| ApiError::Internal("アクターが見つかりません".to_owned()))?;
        seiran_common::repository::media_file::set_drive_sensitive(
            &state.db,
            actor.id,
            media_file_id,
            is_sensitive,
        )
        .await
        .map_err(|e| ApiError::Internal(format!("NSFW 指定の保存失敗: {}", e)))?;
        file.is_sensitive = is_sensitive;
    }
    Ok(Json(file))
}

/// アップロードされた1ファイル（multipart から取り出した内容）。
pub(crate) struct UploadedFile<'a> {
    pub bytes: Vec<u8>,
    /// "avatar" | "banner" | "emoji" | "post" | "login_background"
    pub media_type: &'a str,
    pub deliver_to_bsky: bool,
    pub original_filename: Option<String>,
}

/// 認証済みユーザーのアップロードを検証して保存する（`POST /api/drive/files/create` と、
/// Mastodon 互換のメディアアップロード・プロフィール画像更新の共通手順）。
pub(crate) async fn store_uploaded_file(
    state: &AppState,
    auth: &AuthUser,
    file: UploadedFile<'_>,
) -> Result<Json<DriveFileResponse>, ApiError> {
    let UploadedFile {
        bytes: raw_bytes,
        media_type: media_type_str,
        deliver_to_bsky,
        original_filename,
    } = file;
    let role = state
        .users
        .find_role_by_user_id(auth.user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?
        .unwrap_or_else(|| "user".to_owned());

    // アップローダーのアクター情報を取得（Bsky動画パイプライン結合にはDID/署名鍵も必要）
    let actor = state
        .actors
        .find_local_by_user_id(auth.user_id)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;
    let actor_id = actor.as_ref().map(|a| a.id);

    let max_bytes = match role.as_str() {
        "admin" => 100 * 1024 * 1024,
        "moderator" => 50 * 1024 * 1024,
        _ => 10 * 1024 * 1024,
    };
    if raw_bytes.len() > max_bytes {
        return Err(ApiError::BadRequest("MEDIA_FILE_TOO_LARGE".to_owned()));
    }

    let kind = match media_type_str {
        "avatar" => MediaKind::Avatar,
        "banner" | "login_background" => MediaKind::Banner,
        "emoji" => MediaKind::Emoji,
        _ => MediaKind::Post,
    };

    // マジックバイトで実際のファイル種別を判定する。
    let sniffed_mime = sniff_mime_type(&raw_bytes, "application/octet-stream");
    let is_image = sniffed_mime.starts_with("image/");

    // アバター・バナー・絵文字は画像限定（動画・音声は投稿添付とログイン画面背景のみ許可、#243）
    let allows_video_or_audio =
        matches!(kind, MediaKind::Post) || media_type_str == "login_background";
    if !allows_video_or_audio && !is_image {
        return Err(ApiError::BadRequest(
            "画像ファイルのみアップロードできます".to_owned(),
        ));
    }

    let md5 = format!("{:x}", md5::compute(&raw_bytes));

    if is_image {
        return create_image_file(state, actor_id, &raw_bytes, kind, md5, original_filename).await;
    }

    create_video_or_audio_file(
        state,
        actor.as_ref(),
        raw_bytes,
        sniffed_mime,
        deliver_to_bsky,
        md5,
        original_filename,
    )
    .await
}

/// 画像アップロード処理（Exif整理・Orientation補正・WebP変換・重複排除）。
async fn create_image_file(
    state: &AppState,
    actor_id: Option<i64>,
    raw_bytes: &[u8],
    kind: MediaKind,
    md5: String,
    original_filename: Option<String>,
) -> Result<Json<DriveFileResponse>, ApiError> {
    let bsky_kind = match kind {
        MediaKind::Post => Some(BskyImageKind::Post),
        MediaKind::Avatar => Some(BskyImageKind::Avatar),
        MediaKind::Banner => Some(BskyImageKind::Banner),
        MediaKind::Emoji => None,
    };
    let bsky_max_bytes = kind.bsky_blob_max_bytes();
    let pipeline =
        prepare_image(raw_bytes, kind).map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let outcome = media_store::store_image(state, pipeline, actor_id).await?;
    let record = outcome.record;

    // 保存画像が Bsky の blob 上限を超えるときは、Bsky に載せる分の変換版を非同期に作る。
    // レスポンスは待たせない（投稿・プロフィールの Bsky コミットが完了を待ち合わせる）。
    if let (Some(kind), Some(max_bytes)) = (bsky_kind, bsky_max_bytes) {
        if record.size > max_bytes as i64 && !record.is_animated_image {
            match seiran_common::repository::media_bsky_variant::insert_pending(
                &state.db, record.id,
            )
            .await
            {
                Ok(true) => state.enqueue_bsky_image_variant(record.id, kind).await,
                Ok(false) => {}
                Err(e) => tracing::error!(
                    "[drive] Bsky向け画像変換の登録失敗 media_file_id={}: {}",
                    record.id,
                    e
                ),
            }
        }
    }

    let url = build_public_url(
        state.storage_providers.as_ref(),
        record.storage_provider_id,
        &record.storage_key,
    )
    .await;
    // 画像は別途縮小サムネイルを持たないため、本体と同じURLをthumbnailUrlとして返す。
    // Misskeyクライアント（Aria等）はDriveFile.thumbnailUrlが無いと投稿フォームの
    // プレビューで画像を表示せずアイコンにフォールバックするため必須。
    let thumbnail_url = Some(url.clone());
    let name = original_filename.unwrap_or_else(|| default_file_name(record.id, &record.mime_type));
    let kind = record.mime_type.clone();
    Ok(Json(DriveFileResponse {
        id: record.id.to_string(),
        url,
        sha256: record.sha256.clone(),
        blurhash: record.blurhash.clone(),
        width: record.width.map(|w| w as u32),
        height: record.height.map(|h| h as u32),
        size: record.size,
        mime_type: record.mime_type.clone(),
        is_reused: outcome.is_reused,
        duration_ms: None,
        thumbnail_url,
        created_at: record.created_at,
        name,
        kind,
        md5,
        is_sensitive: false,
        properties: DriveFileProperties {
            width: record.width.map(|w| w as u32),
            height: record.height.map(|h| h as u32),
        },
        is_animated_image: record.is_animated_image,
    }))
}

/// 動画・音声アップロード処理。トランスコードはせず原本をそのまま保存し、
/// ffmpeg でメタデータ（再生時間・解像度）とサムネイルフレームのみ抽出する。
async fn create_video_or_audio_file(
    state: &AppState,
    actor: Option<&Actor>,
    raw_bytes: Vec<u8>,
    mime_type: String,
    deliver_to_bsky: bool,
    md5: String,
    original_filename: Option<String>,
) -> Result<Json<DriveFileResponse>, ApiError> {
    let actor_id = actor.map(|a| a.id);
    if !is_allowed_video_or_audio_mime(&mime_type) {
        return Err(ApiError::BadRequest(format!(
            "対応していないファイル形式です: {}",
            mime_type
        )));
    }

    let sha256 = hex::encode(Sha256::digest(&raw_bytes));
    let size = raw_bytes.len() as i64;

    let probed = probe_video_or_audio(&raw_bytes, ext_for_mime_type(&mime_type)).await;
    let thumbnail = probed
        .thumbnail_frame
        .as_deref()
        .and_then(|frame| prepare_image(frame, MediaKind::Post).ok())
        .map(|pipeline| match pipeline {
            ImagePipeline::Static { resized, .. } => resized,
            ImagePipeline::AnimatedPassthrough(p) => p,
        });
    let blurhash = thumbnail.as_ref().map(|t| t.blurhash.clone());

    // 重複排除: blurhash が求まった（動画）場合は (sha256, blurhash) 一致、
    // そうでない（音声）場合は sha256 のみ（blurhash IS NULL の行に限定）で判定する。
    let existing = if let Some(bh) = &blurhash {
        state
            .media_files
            .find_by_sha256_and_blurhash(&sha256, bh)
            .await
    } else {
        state.media_files.find_by_sha256(&sha256).await
    }
    .map_err(|e| ApiError::Internal(e.to_string()))?;

    if let Some(existing) = existing {
        state
            .media_files
            .touch_last_uploaded_at(existing.id)
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        // 同一 sha256 の既存レコードを再利用する場合でも、過去の Bsky 動画パイプライン
        // 提出が 'failed'（またはそもそも未提出）のままだと、再アップロードしても
        // 永久に video embed 化されないため、再送信を試みる。音声は Bsky には専用embedが
        // 無いため、グレー背景動画に変換してから提出する。
        let existing_is_video = existing.mime_type.starts_with("video/");
        let existing_is_audio = existing.mime_type.starts_with("audio/");
        if (existing_is_video || existing_is_audio) && deliver_to_bsky {
            if let Some(actor) = actor {
                let status = seiran_common::repository::media_file::bsky_video_status(
                    &state.db,
                    existing.id,
                )
                .await
                .ok()
                .flatten();
                if !matches!(status.as_deref(), Some("pending") | Some("ready")) {
                    let bytes_for_pipeline = if existing_is_audio {
                        convert_audio_to_gray_video(
                            &raw_bytes,
                            ext_for_mime_type(&existing.mime_type),
                        )
                        .await
                    } else {
                        Some(raw_bytes.clone())
                    };
                    if let Some(bytes_for_pipeline) = bytes_for_pipeline {
                        submit_to_bsky_video_pipeline(
                            state,
                            actor,
                            existing.id,
                            bytes_for_pipeline,
                        )
                        .await;
                    }
                }
            }
        }

        let url = build_public_url(
            state.storage_providers.as_ref(),
            existing.storage_provider_id,
            &existing.storage_key,
        )
        .await;
        let thumbnail_url = match &existing.thumbnail_key {
            Some(key) => Some(
                build_public_url(
                    state.storage_providers.as_ref(),
                    existing.storage_provider_id,
                    key,
                )
                .await,
            ),
            None => None,
        };
        let name = original_filename
            .unwrap_or_else(|| default_file_name(existing.id, &existing.mime_type));
        let kind = existing.mime_type.clone();
        return Ok(Json(DriveFileResponse {
            id: existing.id.to_string(),
            url,
            sha256: existing.sha256,
            blurhash: existing.blurhash,
            width: existing.width.map(|w| w as u32),
            height: existing.height.map(|h| h as u32),
            size: existing.size,
            mime_type: existing.mime_type,
            is_reused: true,
            duration_ms: existing.duration_ms.map(|d| d as i64),
            thumbnail_url,
            created_at: existing.created_at,
            name,
            kind,
            md5,
            is_sensitive: false,
            properties: DriveFileProperties {
                width: existing.width.map(|w| w as u32),
                height: existing.height.map(|h| h as u32),
            },
            is_animated_image: existing.is_animated_image,
        }));
    }

    let provider = select_provider(state.storage_providers.as_ref(), size)
        .await
        .map_err(map_selector_error)?;
    check_quota(state, &provider, size).await?;

    let s3 = S3StorageClient::new(&provider);

    // サムネイルを先にアップロード（本体より小さく、失敗時のロールバック対象が少なくて済む）
    let thumbnail_key = if let Some(ref thumb) = thumbnail {
        let key = format!("media/{}-thumb.webp", Uuid::new_v4());
        s3.put(&key, thumb.data.clone(), "image/webp")
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        Some(key)
    } else {
        None
    };

    // Bsky動画パイプラインへの提出用バイト列を用意する（deliver_to_bsky=falseでは不要）。
    // 動画はそのまま、音声は「グレー背景515x75の静止画 + 音声トラック」のmp4に変換して
    // 提出する。Bskyには音声専用embedが無く動画embedしか無いため。
    let video_bytes_for_bsky = if !deliver_to_bsky {
        None
    } else if mime_type.starts_with("video/") {
        Some(raw_bytes.clone())
    } else if mime_type.starts_with("audio/") {
        convert_audio_to_gray_video(&raw_bytes, ext_for_mime_type(&mime_type)).await
    } else {
        None
    };

    let ext = ext_for_mime_type(&mime_type);
    let storage_key = format!("media/{}.{}", Uuid::new_v4(), ext);
    // 保存用バイト列のみfaststart化する（sha256による重複排除やBsky動画パイプライン
    // 提出は、アップロードされた生バイト列のまま扱う）。
    let bytes_to_store = if is_faststart_eligible_mime(&mime_type) {
        faststart_video(&raw_bytes, ext).await
    } else {
        raw_bytes
    };
    let public_url = s3
        .put(&storage_key, bytes_to_store, &mime_type)
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    let id = generate_snowflake_id(Utc::now());
    let (record, inserted) = state
        .media_files
        .upsert(CreateMediaFile {
            id,
            storage_provider_id: provider.id,
            sha256: sha256.clone(),
            blurhash: blurhash.clone(),
            size,
            width: probed.width.map(|w| w as i32),
            height: probed.height.map(|h| h as i32),
            mime_type: mime_type.clone(),
            storage_key,
            duration_ms: probed.duration_ms.map(|d| d as i32),
            thumbnail_key: thumbnail_key.clone(),
            uploaded_by_actor_id: actor_id,
            is_animated_image: false,
        })
        .await
        .map_err(|e| ApiError::Internal(e.to_string()))?;

    // 動画かつBsky配信あり要求時、Bluesky公式動画パイプラインへ提出する。
    // uploadVideo自体は同期・即時（ジョブ受理確認のみ）で、アップロードAPIの
    // レスポンスはブロックしない。完了待ちは`Job::BskyVideoPoll`に委ねる。
    if let (Some(video_bytes), Some(actor)) = (video_bytes_for_bsky, actor) {
        submit_to_bsky_video_pipeline(state, actor, record.id, video_bytes).await;
    }

    let thumbnail_url = match &thumbnail_key {
        Some(key) => {
            Some(build_public_url(state.storage_providers.as_ref(), provider.id, key).await)
        }
        None => None,
    };

    let name = original_filename.unwrap_or_else(|| default_file_name(record.id, &mime_type));
    let kind = mime_type.clone();
    Ok(Json(DriveFileResponse {
        id: record.id.to_string(),
        url: public_url,
        sha256,
        blurhash,
        width: probed.width,
        height: probed.height,
        size,
        mime_type,
        is_reused: !inserted,
        duration_ms: probed.duration_ms,
        thumbnail_url,
        created_at: record.created_at,
        name,
        kind,
        md5,
        is_sensitive: false,
        properties: DriveFileProperties {
            width: probed.width,
            height: probed.height,
        },
        is_animated_image: false,
    }))
}

const BSKY_VIDEO_SERVICE_HOST: &str = "https://video.bsky.app";

/// Bluesky公式動画パイプライン（`app.bsky.video.uploadVideo`）へ動画を提出する。
/// 同期的だが即時（ジョブ受理確認のみ）で、完了までは待たない
/// （`Job::BskyVideoPoll`がバックグラウンドで完了を待つ）。
/// 失敗しても`media_files.bsky_video_status='failed'`を記録するだけで、
/// アップロードAPI自体は成功として扱う（動画はローカル保存済みのため）。
async fn submit_to_bsky_video_pipeline(
    state: &AppState,
    actor: &Actor,
    media_file_id: i64,
    video_bytes: Vec<u8>,
) {
    let (Some(did), Some(pem)) = (actor.at_did.as_deref(), actor.at_signing_key_pem.as_deref())
    else {
        tracing::warn!(
            "[BskyVideo] at_did/at_signing_key_pem 未設定のためスキップ media_file_id={}",
            media_file_id
        );
        mark_bsky_video_failed(state, media_file_id).await;
        return;
    };

    let own_pds_did = format!("did:web:{}", state.local_domain);
    let jwt = match sign_service_auth_jwt(pem, did, &own_pds_did, "com.atproto.repo.uploadBlob") {
        Ok(j) => j,
        Err(e) => {
            tracing::error!(
                "[BskyVideo] JWT署名失敗 media_file_id={}: {}",
                media_file_id,
                e
            );
            mark_bsky_video_failed(state, media_file_id).await;
            return;
        }
    };

    let upload_url = format!(
        "{}/xrpc/app.bsky.video.uploadVideo?did={}&name=seiran-{}.mp4",
        BSKY_VIDEO_SERVICE_HOST,
        urlencoding::encode(did),
        media_file_id,
    );

    let resp = state
        .ap_client
        .http
        .post(&upload_url)
        .header("Authorization", format!("Bearer {}", jwt))
        .header("Content-Type", "video/mp4")
        .body(video_bytes)
        .send()
        .await;

    let resp = match resp {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(
                "[BskyVideo] uploadVideoリクエスト失敗 media_file_id={}: {}",
                media_file_id,
                e
            );
            mark_bsky_video_failed(state, media_file_id).await;
            return;
        }
    };

    let status = resp.status();
    let body_text = resp.text().await.unwrap_or_default();

    // 同一内容の動画が既にBluesky側で処理済みの場合、409 Conflict + "already_exists"
    // だが有効なjobIdは返ってくる。この場合も成功として扱う。
    // jobIdが空文字列の場合は「失敗レスポンスにたまたまjobIdフィールドが存在した」
    // だけなので無効扱いする（成功扱いするとエラー詳細が握り潰される）。
    let job_id = serde_json::from_str::<serde_json::Value>(&body_text)
        .ok()
        .and_then(|v| {
            v.get("jobId")
                .and_then(|j| j.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    v.get("jobStatus")
                        .and_then(|j| j.get("jobId"))
                        .and_then(|j| j.as_str())
                        .map(|s| s.to_string())
                })
        })
        .filter(|s| !s.is_empty());

    let Some(job_id) = job_id else {
        tracing::error!(
            "[BskyVideo] uploadVideo失敗 media_file_id={} status={} body={}",
            media_file_id,
            status,
            body_text
        );
        mark_bsky_video_failed(state, media_file_id).await;
        return;
    };
    if !status.is_success() {
        tracing::info!(
            "[BskyVideo] uploadVideo非2xxだがjobId取得 media_file_id={} status={} jobId={}",
            media_file_id,
            status,
            job_id
        );
    }

    if let Err(e) = seiran_common::repository::media_file::mark_bsky_video_pending(
        &state.db,
        media_file_id,
        &job_id,
    )
    .await
    {
        tracing::error!(
            "[BskyVideo] DB更新失敗 media_file_id={}: {}",
            media_file_id,
            e
        );
        return;
    }

    if let Err(e) = state
        .job_queue
        .enqueue(Job::BskyVideoPoll { media_file_id }, priority::HIGH)
        .await
    {
        tracing::error!(
            "[BskyVideo] ジョブ投入失敗 media_file_id={}: {}",
            media_file_id,
            e
        );
    }
}

async fn mark_bsky_video_failed(state: &AppState, media_file_id: i64) {
    let _ = seiran_common::repository::media_file::mark_bsky_video_failed(&state.db, media_file_id)
        .await;
}

/// 既存の `MediaFile` レコードから Misskey 互換 `DriveFile` レスポンスを組み立てる
/// （`POST /api/drive/files`・`drive/files/show` 用。新規アップロード時の
/// `create_image_file`/`create_video_or_audio_file` はレスポンスをストレージ保存と
/// 同じ手順内で組み立てるため、こちらは流用しない）。
///
/// `is_sensitive` は閲覧している利用者自身がドライブで付けた NSFW 指定
/// （`media_file::drive_sensitive_ids`）。
pub(crate) async fn to_drive_file_response(
    state: &AppState,
    record: &MediaFile,
    is_sensitive: bool,
) -> DriveFileResponse {
    let url = build_public_url(
        state.storage_providers.as_ref(),
        record.storage_provider_id,
        &record.storage_key,
    )
    .await;
    let thumbnail_url = match &record.thumbnail_key {
        Some(key) => Some(
            build_public_url(
                state.storage_providers.as_ref(),
                record.storage_provider_id,
                key,
            )
            .await,
        ),
        None if record.mime_type.starts_with("image/") => Some(url.clone()),
        None => None,
    };
    DriveFileResponse {
        id: record.id.to_string(),
        url,
        sha256: record.sha256.clone(),
        blurhash: record.blurhash.clone(),
        width: record.width.map(|w| w as u32),
        height: record.height.map(|h| h as u32),
        size: record.size,
        mime_type: record.mime_type.clone(),
        is_reused: false,
        duration_ms: record.duration_ms.map(|d| d as i64),
        thumbnail_url,
        created_at: record.created_at,
        name: default_file_name(record.id, &record.mime_type),
        kind: record.mime_type.clone(),
        // media_files は md5 を保持しない（重複排除は sha256 のみで行う）ため、
        // 新規アップロード直後（呼び出し元が生バイト列から計算済み）以外は埋められない。
        md5: String::new(),
        is_sensitive,
        properties: DriveFileProperties {
            width: record.width.map(|w| w as u32),
            height: record.height.map(|h| h as u32),
        },
        is_animated_image: record.is_animated_image,
    }
}

/// Misskeyワイヤー互換の`name`フィールド用。クライアントが元のファイル名を送ってこなかった
/// 場合のフォールバック名を、MIME typeから推測した拡張子付きで生成する。
pub(crate) fn default_file_name(id: i64, mime_type: &str) -> String {
    let ext = match mime_type {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/gif" => "gif",
        "image/avif" => "avif",
        "image/webp" => "webp",
        _ => ext_for_mime_type(mime_type),
    };
    format!("seiran-{}.{}", id, ext)
}

pub(crate) fn map_selector_error(e: SelectorError) -> ApiError {
    match e {
        SelectorError::NoAvailableProvider => {
            ApiError::ServiceUnavailable("STORAGE_NOT_CONFIGURED")
        }
        SelectorError::QuotaExceeded => ApiError::InsufficientStorage,
        SelectorError::Db(db_e) => ApiError::Internal(db_e.to_string()),
    }
}

/// クォータ二重チェック（プロバイダー確定後、PUT 前に明示的に確認）
pub(crate) async fn check_quota(
    state: &AppState,
    provider: &seiran_common::repository::StorageProvider,
    upload_size: i64,
) -> Result<(), ApiError> {
    seiran_common::storage::media_store::check_quota(
        state.storage_providers.as_ref(),
        provider,
        upload_size,
    )
    .await
    .map_err(media_store::map_media_store_error)
}

/// 既存レコードの公開 URL を provider の public_url + storage_key で組み立てる。
/// provider が取得できなかった場合は storage_key をそのまま返す（フォールバック）。
pub(crate) async fn build_public_url(
    providers: &dyn StorageProviderRepository,
    provider_id: i64,
    storage_key: &str,
) -> String {
    match providers.find_by_id(provider_id).await {
        Ok(Some(p)) => format!("{}/{}", p.public_url.trim_end_matches('/'), storage_key),
        _ => storage_key.to_owned(),
    }
}

/// `GET /api/media/:media_file_id/watch`
///
/// 音声・動画の簡易視聴ページ。Bsky の `app.bsky.embed.external` は音声専用の
/// embed typeを持たず、動画も `bsky_video_status='ready'` でなければ external
/// フォールバックになる（`AtpCommitService::commit_post`）。そのリンク先が
/// メディアファイルの直リンクだとブラウザがダウンロードしてしまい再生できない
/// ため、`<audio>`/`<video>` タグ1個だけの簡素なHTMLを返す。
pub async fn watch_media(
    Path(media_file_id): Path<i64>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let mf = match state.media_files.find_by_id(media_file_id).await {
        Ok(Some(mf)) => mf,
        Ok(None) => return ApiError::NotFound("NOT_FOUND").into_response(),
        Err(e) => {
            tracing::error!("[watch_media] DB エラー: {}", e);
            return ApiError::Internal(e.to_string()).into_response();
        }
    };

    let url = build_public_url(
        state.storage_providers.as_ref(),
        mf.storage_provider_id,
        &mf.storage_key,
    )
    .await;
    let tag = if mf.mime_type.starts_with("video/") {
        "video"
    } else {
        "audio"
    };
    let html = format!(
        r#"<!doctype html>
<html>
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>seiran メディア</title>
<style>
html,body{{margin:0;height:100%;background:#000;display:flex;align-items:center;justify-content:center}}
{tag}{{max-width:100%;max-height:100%}}
</style>
</head>
<body>
<{tag} src="{url}" controls autoplay playsinline></{tag}>
</body>
</html>"#
    );
    Html(html).into_response()
}
