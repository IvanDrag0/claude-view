//! Stage A — JSONL bytes → typed `SessionDoc`.
//!
//! Splits on `\n`, skips blank lines, and deserialises each remaining
//! line into a `StatsLine`. Malformed lines are skipped and their count
//! is logged; input with no valid line returns the first line's error.
//!
//! The parser takes a `ParserVersion` argument so future protocol
//! changes can fan out here without widening the signature.

use claude_view_core::session_stats::{warn_skipped_lines, StatsLine};

use crate::doc::SessionDoc;
use crate::version::ParserVersion;

/// Errors returned by `parse_jsonl`.
#[derive(Debug, thiserror::Error)]
pub enum ParseError {
    /// A single line failed to deserialise into `StatsLine`. The line
    /// number is 1-based and counts all newline-separated segments,
    /// including empty ones.
    #[error("malformed json at line {line}: {source}")]
    MalformedJson {
        line: usize,
        source: serde_json::Error,
    },
}

/// Parse a JSONL byte slice into a `SessionDoc`.
///
/// - Splits on `\n`; empty segments (including a trailing newline) are
///   skipped.
/// - Never panics on arbitrary input — see `tests/properties.rs`.
/// - Skips unparseable lines; returns `Err(MalformedJson)` for the first
///   one when no line is valid.
pub fn parse_jsonl(bytes: &[u8], _v: ParserVersion) -> Result<SessionDoc, ParseError> {
    let mut lines = Vec::new();
    let mut skipped = 0;
    let mut first_error = None;
    for (idx, line_bytes) in bytes.split(|&b| b == b'\n').enumerate() {
        if line_bytes.is_empty() {
            continue;
        }
        match serde_json::from_slice::<StatsLine>(line_bytes) {
            Ok(line) => lines.push(line),
            Err(e) => {
                skipped += 1;
                first_error.get_or_insert(ParseError::MalformedJson {
                    line: idx + 1,
                    source: e,
                });
            }
        }
    }
    if let Some(e) = first_error {
        if lines.is_empty() {
            return Err(e);
        }
        warn_skipped_lines(skipped);
    }
    Ok(SessionDoc { lines })
}
