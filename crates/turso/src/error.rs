use std::fmt;

use crate::{BatchResult, BoxError};

/// Result alias for `turso` operations.
pub type Result<T> = std::result::Result<T, Error>;

/// Errors returned by database, connection, statement, and value operations.
#[derive(Debug)]
pub enum Error {
    ToSqlConversionFailure(BoxError),
    QueryReturnedNoRows,
    ConversionFailure(String),
    Busy(String),
    BusySnapshot(String),
    Interrupt(String),
    Error(String),
    Misuse(String),
    Constraint(String),
    Readonly(String),
    DatabaseFull(String),
    NotAdb(String),
    Corrupt(String),
    IoError(std::io::ErrorKind, &'static str),
    BatchStatementFailed {
        index: usize,
        error: Box<Self>,
        results: Vec<Option<BatchResult>>,
    },
    BatchRollbackFailed {
        error: Box<Self>,
        rollback_error: Box<Self>,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ToSqlConversionFailure(err) => write!(f, "SQL conversion failure: `{err}`"),
            Self::QueryReturnedNoRows => f.write_str("Query returned no rows"),
            Self::ConversionFailure(msg) => write!(f, "Conversion failure: `{msg}`"),
            Self::Busy(msg)
            | Self::BusySnapshot(msg)
            | Self::Interrupt(msg)
            | Self::Error(msg)
            | Self::Misuse(msg)
            | Self::Constraint(msg)
            | Self::Readonly(msg)
            | Self::DatabaseFull(msg)
            | Self::NotAdb(msg)
            | Self::Corrupt(msg) => f.write_str(msg),
            Self::IoError(kind, op) => write!(f, "I/O error ({op}): {kind}"),
            Self::BatchStatementFailed { index, error, .. } => {
                write!(f, "batch statement {index} failed: {error}")
            }
            Self::BatchRollbackFailed {
                error,
                rollback_error,
            } => write!(f, "{error}; rollback also failed: {rollback_error}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ToSqlConversionFailure(err) => Some(err.as_ref()),
            Self::BatchStatementFailed { error, .. } | Self::BatchRollbackFailed { error, .. } => {
                Some(error.as_ref())
            }
            _ => None,
        }
    }
}

impl From<Box<turso_core::LimboError>> for Error {
    fn from(value: Box<turso_core::LimboError>) -> Self {
        (*value).into()
    }
}

impl From<turso_core::LimboError> for Error {
    fn from(value: turso_core::LimboError) -> Self {
        match value {
            turso_core::LimboError::ForeignKeyConstraint(err)
            | turso_core::LimboError::Constraint(err) => Self::Constraint(err),
            turso_core::LimboError::Corrupt(err) => Self::Corrupt(err),
            turso_core::LimboError::NotADB => Self::NotAdb("file is not a database".to_owned()),
            err @ (turso_core::LimboError::DatabaseFull
            | turso_core::LimboError::SequenceExhausted { .. }) => {
                Self::DatabaseFull(err.to_string())
            }
            turso_core::LimboError::ReadOnly => Self::Readonly("database is readonly".to_owned()),
            turso_core::LimboError::Busy => Self::Busy("database is locked".to_owned()),
            err @ turso_core::LimboError::StatementsInProgress(_) => Self::Busy(err.to_string()),
            turso_core::LimboError::BusySnapshot => Self::BusySnapshot(
                "database snapshot is stale, rollback and retry the transaction".to_owned(),
            ),
            turso_core::LimboError::CommitDependencyAborted => Self::BusySnapshot(
                "Commit dependency aborted, rollback and retry the whole transaction".to_owned(),
            ),
            turso_core::LimboError::CompletionError(turso_core::CompletionError::IOError(
                kind,
                op,
            )) => Self::IoError(kind, op),
            other => Self::Error(other.to_string()),
        }
    }
}
