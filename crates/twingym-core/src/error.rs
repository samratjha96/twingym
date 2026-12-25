use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("not found: {resource} {id}")]
    NotFound { resource: String, id: String },

    #[error("invalid argument: {0}")]
    InvalidArgument(String),

    #[error("conflict: {0}")]
    Conflict(String),

    #[error("storage error: {0}")]
    Storage(#[from] rusqlite::Error),

    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
}
