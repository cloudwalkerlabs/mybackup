//! RFC 9457 problem details with stable machine-readable codes.

use axum::extract::rejection::{JsonRejection, PathRejection};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use utoipa::ToSchema;

use crate::config::ConfigError;
use crate::domain::Issue;

pub const PROBLEM_JSON: &str = "application/problem+json";

/// Problem details (RFC 9457). `code` is stable; `title`/`detail` are for humans.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct Problem {
    /// `urn:backup-manager:problem:<code>`.
    #[serde(rename = "type")]
    pub kind: String,
    pub title: String,
    pub status: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Stable machine-readable error code.
    pub code: String,
    /// Field-level validation problems.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<Issue>,
}

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub detail: Option<String>,
    pub errors: Vec<Issue>,
    pub headers: Vec<(header::HeaderName, HeaderValue)>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, detail: impl Into<String>) -> Self {
        Self {
            status,
            code,
            detail: Some(detail.into()),
            errors: vec![],
            headers: vec![],
        }
    }

    pub fn not_found(what: &str) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("{what} not found"),
        )
    }

    pub fn internal() -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            "internal error; see server logs",
        )
    }

    pub fn with_header(mut self, name: header::HeaderName, value: &str) -> Self {
        if let Ok(v) = HeaderValue::from_str(value) {
            self.headers.push((name, v));
        }
        self
    }

    pub fn problem(&self) -> Problem {
        Problem {
            kind: format!("urn:backup-manager:problem:{}", self.code),
            title: self
                .status
                .canonical_reason()
                .unwrap_or("Error")
                .to_string(),
            status: self.status.as_u16(),
            detail: self.detail.clone(),
            code: self.code.to_string(),
            errors: self.errors.clone(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = serde_json::to_vec(&self.problem()).expect("problem serializes");
        let mut res = (self.status, body).into_response();
        let h = res.headers_mut();
        h.insert(header::CONTENT_TYPE, HeaderValue::from_static(PROBLEM_JSON));
        for (k, v) in self.headers {
            h.insert(k, v);
        }
        res
    }
}

impl From<JsonRejection> for ApiError {
    fn from(r: JsonRejection) -> Self {
        let status = r.status();
        let code = match status {
            StatusCode::PAYLOAD_TOO_LARGE => "payload_too_large",
            StatusCode::UNSUPPORTED_MEDIA_TYPE => "unsupported_media_type",
            _ => "invalid_body",
        };
        // `body_text` includes serde's path and message (e.g. "unknown field `x`"); it
        // never contains anything beyond what the client sent.
        Self::new(status, code, r.body_text())
    }
}

impl From<PathRejection> for ApiError {
    fn from(r: PathRejection) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "invalid_path", r.body_text())
    }
}

impl From<ConfigError> for ApiError {
    fn from(e: ConfigError) -> Self {
        match e {
            ConfigError::Invalid(errors) => Self {
                errors,
                ..Self::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "validation_failed",
                    "the configuration is invalid",
                )
            },
            ConfigError::ReadOnly => Self::new(
                StatusCode::CONFLICT,
                "config_read_only",
                "configuration is managed outside the API (read-only mode)",
            ),
            ConfigError::RevisionMismatch { current } => Self::new(
                StatusCode::PRECONDITION_FAILED,
                "revision_mismatch",
                "the configuration changed; fetch it again and retry",
            )
            .with_header(header::ETAG, &etag(&current)),
            ConfigError::ChangedOnDisk => Self::new(
                StatusCode::CONFLICT,
                "config_changed_on_disk",
                e.to_string(),
            ),
            ConfigError::NotFound(what) => Self::not_found(what),
            ConfigError::Conflict { code, message } => {
                Self::new(StatusCode::CONFLICT, code, message)
            }
            ConfigError::Parse { message, .. } => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "config_parse_failed",
                format!("the configuration file is not valid: {message}"),
            ),
            ConfigError::Read { .. } | ConfigError::Write { .. } => {
                tracing::error!(error = %e, "configuration I/O failed");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "config_io_failed",
                    "the configuration file could not be read or written; see server logs",
                )
            }
        }
    }
}

impl From<crate::store::StoreError> for ApiError {
    fn from(e: crate::store::StoreError) -> Self {
        tracing::error!(error = %e, "state database error");
        Self::internal()
    }
}

pub fn etag(revision: &str) -> String {
    format!("\"{revision}\"")
}
