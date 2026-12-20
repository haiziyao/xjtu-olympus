use axum::{
    Json,
    extract::rejection::JsonRejection,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use proto::HeartbeatError;
use serde::Serialize;
use thiserror::Error;

/// HTTP API 统一错误响应类型
#[derive(Debug, Error)]
pub enum ApiError {
    #[error("unauthorized")]
    Unauthorized,

    #[error("invalid JSON payload: {0}")]
    InvalidJson(#[from] JsonRejection),

    #[error("{field} {reason}")]
    InvalidQuery {
        field: &'static str,
        reason: &'static str,
    },

    #[error("validation failed")]
    InvalidHeartbeat(#[from] HeartbeatError),
}

#[derive(Serialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Serialize)]
struct ErrorBody {
    code: &'static str,
    message: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    fields: Vec<FieldError>,
}

#[derive(Serialize)]
struct FieldError {
    path: &'static str,
    message: String,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, message, fields) = match self {
            // 严禁附加 WWW-Authenticate 头，兼容 dashboard.html 自研登录页
            Self::Unauthorized => (
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "unauthorized".to_string(),
                Vec::new(),
            ),
            Self::InvalidJson(err) => (
                StatusCode::BAD_REQUEST,
                "invalid_json",
                err.body_text(),
                Vec::new(),
            ),
            Self::InvalidQuery { .. } => (
                StatusCode::BAD_REQUEST,
                "INVALID_QUERY",
                self.to_string(),
                Vec::new(),
            ),
            Self::InvalidHeartbeat(err) => (
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation_failed",
                "request validation failed".to_string(),
                vec![FieldError {
                    path: "services",
                    message: err.to_string(),
                }],
            ),
        };

        (
            status,
            Json(ErrorEnvelope {
                error: ErrorBody {
                    code,
                    message,
                    fields,
                },
            }),
        )
            .into_response()
    }
}
