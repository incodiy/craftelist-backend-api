use std::collections::BTreeMap;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use thiserror::Error;

use crate::response::ApiEnvelope;

#[derive(Debug, Error)]
pub enum AppError {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Unauthorized(String),
    #[error("{0}")]
    Forbidden(String),
    #[error("{message}")]
    ForbiddenCoded { code: String, message: String },
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{message}")]
    ConflictCoded { code: String, message: String },
    #[error("{message}")]
    Validation {
        message: String,
        errors: BTreeMap<String, Vec<String>>,
    },
    #[error("database error")]
    Database(#[from] sqlx::Error),
    #[error("internal server error")]
    Internal(String),
}

impl AppError {
    pub fn validation(field: impl Into<String>, reason: impl Into<String>) -> Self {
        let mut errors = BTreeMap::new();
        errors.insert(field.into(), vec![reason.into()]);
        Self::Validation {
            message: "Validasi input gagal".to_owned(),
            errors,
        }
    }

    pub fn forbidden_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::ForbiddenCoded {
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn conflict_code(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::ConflictCoded {
            code: code.into(),
            message: message.into(),
        }
    }

    fn status_code(&self) -> StatusCode {
        match self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Unauthorized(_) => StatusCode::UNAUTHORIZED,
            Self::Forbidden(_) | Self::ForbiddenCoded { .. } => StatusCode::FORBIDDEN,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::Conflict(_) | Self::ConflictCoded { .. } => StatusCode::CONFLICT,
            Self::Validation { .. } => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Database(_) | Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = self.status_code();
        let (message, errors) = match self {
            Self::Validation { message, errors } => (message, Some(errors)),
            Self::ForbiddenCoded { code, message } | Self::ConflictCoded { code, message } => {
                let mut map = BTreeMap::new();
                map.insert("code".to_owned(), vec![code]);
                (message, Some(map))
            }
            Self::Database(err) => {
                tracing::error!(error = %err, "database error");
                ("Terjadi kesalahan pada server".to_owned(), None)
            }
            Self::Internal(err) => {
                tracing::error!(error = %err, "internal error");
                ("Terjadi kesalahan pada server".to_owned(), None)
            }
            other => (other.to_string(), None),
        };
        let body = ApiEnvelope::<()>::error(message, errors);
        (status, Json(body)).into_response()
    }
}

pub type AppResult<T> = Result<T, AppError>;
