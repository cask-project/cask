//! The error type shared across cask crates.

use std::fmt;

/// Broad category of a cask error. The CLI maps each kind to an exit code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// The caller supplied invalid input.
    InvalidInput,
    /// A requested object does not exist.
    NotFound,
    /// The request conflicts with the current state.
    Conflict,
    /// A filesystem or network operation failed.
    Io,
    /// The OCI runtime or a workload failed.
    Runtime,
    /// A cask bug or unexpected internal state.
    Internal,
}

impl ErrorKind {
    /// Exit code used by the `cask` CLI for this kind of error.
    pub fn exit_code(self) -> i32 {
        match self {
            ErrorKind::InvalidInput => 2,
            ErrorKind::NotFound => 3,
            ErrorKind::Conflict => 4,
            ErrorKind::Io => 5,
            ErrorKind::Runtime => 6,
            ErrorKind::Internal => 70,
        }
    }
}

/// An error with a category and a human-readable message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaskError {
    kind: ErrorKind,
    message: String,
}

impl CaskError {
    /// Creates an error of the given kind.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// The category of this error.
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The human-readable message.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for CaskError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}: {}", self.kind, self.message)
    }
}

impl std::error::Error for CaskError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_includes_kind_and_message() {
        let e = CaskError::new(ErrorKind::NotFound, "no such container");
        assert_eq!(e.to_string(), "NotFound: no such container");
        assert_eq!(e.kind(), ErrorKind::NotFound);
        assert_eq!(e.message(), "no such container");
    }

    #[test]
    fn is_std_error() {
        fn assert_error<E: std::error::Error>(_: &E) {}
        assert_error(&CaskError::new(ErrorKind::Internal, "x"));
    }

    #[test]
    fn exit_codes_are_distinct() {
        let kinds = [
            ErrorKind::InvalidInput,
            ErrorKind::NotFound,
            ErrorKind::Conflict,
            ErrorKind::Io,
            ErrorKind::Runtime,
            ErrorKind::Internal,
        ];
        let mut codes: Vec<i32> = kinds.iter().map(|k| k.exit_code()).collect();
        codes.sort();
        codes.dedup();
        assert_eq!(codes.len(), kinds.len());
    }
}
