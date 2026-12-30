pub mod advisory_lock;
pub mod ap;
pub mod atp;
pub mod auth;
pub mod avatar;
pub mod bridge_post;
pub mod cloudflare;
pub mod crypto;
pub mod db;
pub mod denied_host;
pub mod did_provision;
pub mod edit_diff;
pub mod email_norm;
pub mod emoji_map;
pub mod event_bus;
pub mod fedi_content_warning;
pub mod follow_approval;
pub mod follow_exec;
pub mod follow_target;
pub mod guides;
pub mod hashtag;
pub mod id;
pub mod jetstream_control;
pub mod jobs;
pub mod lang;
pub mod leader;
pub mod link_target;
pub mod local_domain;
pub mod mention;
pub mod messaging;
pub mod net;
pub mod oembed_whitelist;
pub mod post_edit_text;
pub mod presence;
pub mod queue;
pub mod rate_limit;
pub mod remote_inbound;
pub mod replay_guard;
pub mod repository;
pub mod rotation_key_backfill;
pub mod secrets;
pub mod seiran_actor_merge;
pub mod seiran_post;
pub mod storage;
pub mod streaming;
pub mod system_actor;
pub mod target_resolve;
pub mod totp;
pub mod traits;
pub mod unique_retry;
pub mod username;
pub mod version;
pub mod work_dir;

pub use db::{get_db_pool, run_migrations};
pub use id::{generate_snowflake_id, snowflake_id_floor, snowflake_id_time};
pub use lang::{
    is_supported_display_language, is_supported_language, SUPPORTED_DISPLAY_LANGUAGES,
    SUPPORTED_LANGUAGES,
};
pub use local_domain::{
    domain_candidate_from_host, resolve_local_domain, watch_until_confirmed, LocalDomain,
};
pub use messaging::Messaging;
pub use system_actor::{
    ensure_relay_agent_actor, ensure_system_proxy_actor, resolve_relay_agent_actor_id,
    resolve_system_proxy_actor_id,
};
pub use tokio_util::sync::CancellationToken;
pub use username::{
    is_reserved_username, is_valid_local_username, strip_local_domain_suffix, PROXY_ACTOR_USERNAME,
    RESERVED_LOCAL_USERNAMES,
};

/// プロフィールのキーバリュー項目（#62）の最大件数。Mastodon 等のデフォルト（4件）に合わせる。
pub const MAX_PROFILE_FIELDS: usize = 4;

/// サイトカラー（`site_settings.site_color`）が未設定のときの色。画面の既定のアクセント色
/// （`frontend/src/index.css` の `--accent`）と同じで、管理画面のサイト設定も「空欄で既定色」と
/// 案内している。nodeinfo の `themeColor` など、外へ色を伝えるときに未設定の代わりに使う。
pub const DEFAULT_SITE_COLOR: &str = "#2563eb";

/// プロフィールの「別のアカウント」（alsoKnownAs、AP Moveの語彙をプロフィール表示・
/// 相互検証用途に転用したseiran独自拡張）の最大登録件数。
pub const MAX_ALSO_KNOWN_AS: usize = 10;
pub use ap::{ApClient, ApError};
pub use atp::{AtpCommitError, AtpCommitEvent, AtpCommitService};
pub use auth::local::VerifiedUser;
pub use auth::{AuthError, LocalAuthProvider, VerifiedAtpAccess, VerifiedAtpRefresh};
pub use crypto::{decrypt as crypto_decrypt, encrypt as crypto_encrypt, CryptoError};
pub use queue::worker::{
    priority as job_priority, DeliveryConfig, FollowExecConfig, InboxContext, JobContext,
    WorkerConfig, DEFAULT_MAX_CONCURRENT_JOBS,
};
pub use queue::{create_job_queue, InMemoryJobQueue, RedisJobQueue, WorkerEngine};
pub use repository::{
    CreateMediaFile, MediaFile, MediaFileError, MediaFileRepository, PgMediaFileRepository,
    ResolvedMediaFile,
};
pub use repository::{
    CreateStorageProvider, PgStorageProviderRepository, StorageProvider, StorageProviderError,
    StorageProviderRepository, UpdateStorageProvider,
};
pub use repository::{PgSiteSettingsRepository, SiteSettingsRepository};
pub use secrets::{Secrets, SecretsError, SecretsFile};
pub use storage::{
    convert_audio_to_gray_video, ext_for_mime_type, faststart_video,
    is_allowed_video_or_audio_mime, is_faststart_eligible_mime, prepare_image,
    probe_video_or_audio, select_provider, sniff_mime_type, ExifSanitizedImage, ImagePipeline,
    ImageProcessingError, MediaKind, MediaProbeError, MediaStore, MediaStoreError, ProbedMedia,
    ProcessedImage, S3Error, S3StorageClient, SelectorError, UploadOutcome, AUDIO_VIDEO_HEIGHT,
    AUDIO_VIDEO_WIDTH,
};
pub use streaming::{StreamEvent, StreamHub};
pub use traits::{ApDeliveryKind, Job, JobQueue, PrevApReaction};
