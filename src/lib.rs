mod engine;
mod format;
mod report;

pub use engine::{protect, recover, verify};
pub use format::{Config, Estimate, MANIFEST_NAME, estimate};
pub use report::{BlockIssue, BlockState, IntegrityMap, JobControl, Phase, Progress, Report};

use std::error::Error as StdError;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum Error {
    Config(&'static str),
    Manifest(&'static str),
    Path(String),
    Io {
        action: &'static str,
        path: PathBuf,
        source: io::Error,
    },
    Coding(reed_solomon_erasure::Error),
    InputChanged,
    Cancelled,
}

impl Error {
    fn io(action: &'static str, path: &Path, source: io::Error) -> Self {
        Self::Io {
            action,
            path: path.to_path_buf(),
            source,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(message) => write!(f, "Invalid configuration. {message}"),
            Self::Manifest(message) => write!(f, "Invalid recovery manifest. {message}"),
            Self::Path(message) => f.write_str(message),
            Self::Io {
                action,
                path,
                source,
            } => write!(f, "{action} “{}” failed. {source}", path.display()),
            Self::Coding(source) => write!(f, "Reed–Solomon coding failed. {source}"),
            Self::InputChanged => {
                f.write_str("The input file changed while it was being protected.")
            }
            Self::Cancelled => f.write_str("Operation cancelled."),
        }
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            Self::Coding(source) => Some(source),
            _ => None,
        }
    }
}

impl From<reed_solomon_erasure::Error> for Error {
    fn from(source: reed_solomon_erasure::Error) -> Self {
        Self::Coding(source)
    }
}
