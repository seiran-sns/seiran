use axum::{
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;

#[derive(Debug, Serialize)]
struct ApiErrorBody {
    /// 既存フロントエンド（`frontend/src/api/client.ts`）が読む後方互換フィールド。
    code: String,
    /// Misskey クライアントが読む `error.code` / `error.message` に寄せた入れ子表現。
    /// 実際の Misskey はここに `id`（UUID のエラー種別識別子）・`kind` も含めるが、
    /// seiran はエラーごとの ID レジストリを持たないため未対応（付与すると誤った識別子を
    /// 騙ることになるため、無理に埋めない）。
    error: ApiErrorDetail,
}

#[derive(Debug, Serialize)]
struct ApiErrorDetail {
    code: String,
    message: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("{0}")]
    Unauthorized(&'static str),
    #[error("{0}")]
    NotFound(&'static str),
    /// パスはあるがメソッドが違う（HTTP 405）
    #[error("METHOD_NOT_ALLOWED")]
    MethodNotAllowed,
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Conflict(&'static str),
    #[error("{0}")]
    Forbidden(&'static str),
    #[error("{0}")]
    ServiceUnavailable(&'static str),
    /// 上流（リモートサーバー・外部 AppView 等）からの取得・応答に失敗した場合（HTTP 502）
    #[error("{0}")]
    BadGateway(String),
    /// ストレージプロバイダーのクォータ超過（HTTP 507）
    #[error("ストレージ容量が不足しています")]
    InsufficientStorage,
    /// レート制限超過（HTTP 429）。`code`はクライアント表示用エラーコード、
    /// `retry_after_secs`は`Retry-After`ヘッダーに設定する秒数。
    #[error("{0}")]
    TooManyRequests(&'static str, Option<u64>),
    /// `msg` はサーバーログにのみ出力され、クライアントには `INTERNAL_ERROR` コードのみ返す
    #[error("内部エラー: {0}")]
    Internal(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let retry_after_secs = match &self {
            ApiError::TooManyRequests(_, secs) => *secs,
            _ => None,
        };
        let (status, code) = match self {
            ApiError::Unauthorized(c) => (StatusCode::UNAUTHORIZED, c.to_owned()),
            ApiError::NotFound(c) => (StatusCode::NOT_FOUND, c.to_owned()),
            ApiError::MethodNotAllowed => (
                StatusCode::METHOD_NOT_ALLOWED,
                "METHOD_NOT_ALLOWED".to_owned(),
            ),
            ApiError::BadRequest(c) => (StatusCode::BAD_REQUEST, c),
            ApiError::Conflict(c) => (StatusCode::CONFLICT, c.to_owned()),
            ApiError::Forbidden(c) => (StatusCode::FORBIDDEN, c.to_owned()),
            ApiError::ServiceUnavailable(c) => (StatusCode::SERVICE_UNAVAILABLE, c.to_owned()),
            ApiError::BadGateway(c) => (StatusCode::BAD_GATEWAY, c),
            ApiError::InsufficientStorage => (
                StatusCode::INSUFFICIENT_STORAGE,
                "STORAGE_QUOTA_EXCEEDED".to_owned(),
            ),
            ApiError::TooManyRequests(c, _) => (StatusCode::TOO_MANY_REQUESTS, c.to_owned()),
            ApiError::Internal(msg) => {
                tracing::error!("[ERROR] {}", msg);
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "INTERNAL_ERROR".to_owned(),
                )
            }
        };
        // message は Internal のログ詳細を漏らさないよう、常に外部公開済みの code を再利用する。
        let body = ApiErrorBody {
            code: code.clone(),
            error: ApiErrorDetail {
                code: code.clone(),
                message: code,
            },
        };
        let mut response = (status, Json(body)).into_response();
        if let Some(secs) = retry_after_secs {
            if let Ok(value) = HeaderValue::from_str(&secs.to_string()) {
                response.headers_mut().insert("Retry-After", value);
            }
        }
        response
    }
}

impl From<seiran_common::edit_diff::EditConflict> for ApiError {
    fn from(_: seiran_common::edit_diff::EditConflict) -> Self {
        ApiError::Conflict("EDIT_CONFLICT")
    }
}
