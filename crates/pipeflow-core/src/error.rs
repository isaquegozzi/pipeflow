use std::path::PathBuf;
use thiserror::Error;

pub type CoreResult<T> = Result<T, CoreError>;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("profile '{0}' not found")]
    ProfileNotFound(String),

    #[error("audio node matching '{0}' not found")]
    NodeNotFound(String),

    #[error("virtual bus '{0}' not found")]
    BusNotFound(String),

    #[error("invalid virtual bus name '{0}': use lowercase letters, digits, '-' or '_'")]
    InvalidBusName(String),

    #[error("invalid volume specification '{0}' (expected e.g. '75%', '0.8', '+5%', '-10%')")]
    InvalidVolume(String),

    #[error("failed to read config at {path}: {source}")]
    ConfigRead {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse config at {path}: {source}")]
    ConfigParse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },

    #[error("failed to write config at {path}: {source}")]
    ConfigWrite {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to serialize config: {0}")]
    ConfigSerialize(#[from] toml::ser::Error),

    #[error("audio backend error: {0}")]
    Backend(String),
}
