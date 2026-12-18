//! Stable failure codes shared by socket replies and the operation log.
use std::fmt;

use anyhow::{Error, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    UmaVersionMismatch,
    RequestDenied,
    RequestInvalid,
    UpdateApprovalRequired,
    UpdateDisabled,
    UpdateDowngradeRefused,
    UpdateInvalidPolicy,
    SourceNotConfigured,
    SourceUnavailable,
    DownloadChecksumMismatch,
    DownloadFailed,
    PackageInstallFailed,
    PackageInvalidManifest,
    OperationCancelled,
    OperationHookFailed,
    OperationInProgress,
    OperationInterrupted,
    OperationRecoveryRequired,
    OperationServiceFailed,
    InternalError,
}

#[derive(Debug)]
struct Failure {
    reason: Reason,
    error: Error,
}

impl fmt::Display for Failure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.error)
    }
}

impl std::error::Error for Failure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.error.source()
    }
}

impl Reason {
    /// Attach a code without changing the diagnostic shown by the CLI.
    pub fn error(self, message: impl Into<String>) -> Error {
        Error::new(Failure { reason: self, error: Error::msg(message.into()) })
    }

    /// Unclassified errors must not be inferred from diagnostic text.
    pub fn from_error(error: &Error) -> Self {
        if let Some(failure) = error.downcast_ref::<Failure>() {
            return failure.reason;
        }
        if matches!(error.downcast_ref::<std::fs::TryLockError>(), Some(std::fs::TryLockError::WouldBlock)) {
            return Self::OperationInProgress;
        }
        Self::InternalError
    }
}

pub(crate) trait WithReason<T> {
    fn with_reason(self, reason: Reason) -> Result<T>;
}

impl<T> WithReason<T> for Result<T> {
    fn with_reason(self, reason: Reason) -> Result<T> {
        self.map_err(|error| {
            if Reason::from_error(&error) != Reason::InternalError {
                return error;
            }
            Error::new(Failure { reason, error })
        })
    }
}
