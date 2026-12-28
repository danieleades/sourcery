//! Optimistic concurrency conflicts.

use std::fmt;

use thiserror::Error;

/// Error indicating a concurrency conflict during append.
///
/// Returned when another writer has appended events to the stream since the
/// aggregate was loaded.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{}", format_conflict(.expected.as_ref(), .actual.as_ref()))]
pub struct ConcurrencyConflict<Pos: fmt::Debug> {
    /// The version we expected (from when we loaded the aggregate).
    /// `None` indicates we expected a new/empty stream.
    pub expected: Option<Pos>,
    /// The actual current version in the store.
    /// `None` indicates the stream is empty (which shouldn't happen in a
    /// conflict).
    pub actual: Option<Pos>,
}

/// Build a human-readable message for a [`ConcurrencyConflict`], including an
/// actionable hint for the caller.
fn format_conflict<Pos: fmt::Debug>(expected: Option<&Pos>, actual: Option<&Pos>) -> String {
    match (expected, actual) {
        (None, Some(actual)) => {
            format!(
                "concurrency conflict: expected new stream, found version {actual:?} (hint: \
                 another process created this aggregate; reload and retry)"
            )
        }
        (Some(expected), actual) => {
            format!(
                "concurrency conflict: expected version {expected:?}, found {actual:?} (hint: \
                 stream was modified; reload and retry)"
            )
        }
        (None, None) => "concurrency conflict: unexpected empty state".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_expected_new_stream_mentions_hint() {
        let conflict: ConcurrencyConflict<u64> = ConcurrencyConflict {
            expected: None,
            actual: Some(42),
        };
        let msg = conflict.to_string();
        assert!(msg.contains("expected new stream"));
        assert!(msg.contains("reload and retry"));
    }

    #[test]
    fn conflict_expected_version_includes_versions() {
        let conflict: ConcurrencyConflict<u64> = ConcurrencyConflict {
            expected: Some(5),
            actual: Some(10),
        };
        let msg = conflict.to_string();
        assert!(msg.contains("expected version"));
        assert!(msg.contains('5'));
        assert!(msg.contains("10"));
    }

    #[test]
    fn conflict_unexpected_empty_state_formats() {
        let conflict: ConcurrencyConflict<u64> = ConcurrencyConflict {
            expected: None,
            actual: None,
        };
        let msg = conflict.to_string();
        assert!(msg.contains("unexpected empty state"));
    }
}
