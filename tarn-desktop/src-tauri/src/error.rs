use serde::ser::SerializeStruct;
use serde::Serialize;
use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum AppError {
    #[error(
        "tarn binary not found (checked TARN_BIN, next to Tarn Studio, PATH, workspace target/{{debug,release}})"
    )]
    BinaryNotFound,

    #[error("the tarn binary chosen in Settings is not a file: {0}")]
    BinaryOverrideMissing(PathBuf),

    #[error("failed to spawn `{binary}`: {source}")]
    Spawn {
        binary: String,
        #[source]
        source: std::io::Error,
    },

    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    #[error("run `{0}` is not active")]
    RunNotFound(String),

    #[error("tarn exited with status {code:?}: {stderr}")]
    Exit { code: Option<i32>, stderr: String },

    #[error("{0}")]
    Other(String),
}

impl AppError {
    /// A stable name for the kind of error, so the frontend can tell a
    /// missing binary (offer to locate one) from any other failure.
    pub fn kind(&self) -> &'static str {
        match self {
            AppError::BinaryNotFound | AppError::BinaryOverrideMissing(_) => "binary_not_found",
            AppError::Spawn { .. } => "spawn",
            AppError::Io(_) => "io",
            AppError::Serde(_) => "serde",
            AppError::RunNotFound(_) => "run_not_found",
            AppError::Exit { .. } => "exit",
            AppError::Other(_) => "other",
        }
    }
}

/// Sent to the frontend as `{ kind, message }`.
impl Serialize for AppError {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut error = serializer.serialize_struct("AppError", 2)?;
        error.serialize_field("kind", self.kind())?;
        error.serialize_field("message", &self.to_string())?;
        error.end()
    }
}

pub type AppResult<T> = Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_reach_the_frontend_as_kind_and_message() {
        let value = serde_json::to_value(AppError::BinaryNotFound).unwrap();
        assert_eq!(value["kind"], "binary_not_found");
        assert!(value["message"]
            .as_str()
            .unwrap()
            .starts_with("tarn binary not found"));
        let value = serde_json::to_value(AppError::Exit {
            code: Some(2),
            stderr: "bad config".into(),
        })
        .unwrap();
        assert_eq!(
            value,
            serde_json::json!({ "kind": "exit", "message": "tarn exited with status Some(2): bad config" })
        );
    }
}
