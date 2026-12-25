//! Session search service.
//!
//! Both `/api/search` and `/api/sessions?q=` end in `search_files()` with
//! the same `SearchFilters`. Search itself runs over raw JSONL files via
//! ripgrep-core; SQLite is used only to pre-filter candidate session IDs.

use std::collections::HashSet;
use std::sync::Arc;

/// Shared filters for all search entry points.
pub use claude_view_db::SearchPrefilter as SearchFilters;
use claude_view_search::types::{MatchHit, SearchResponse, SessionHit};
use claude_view_search::{unified_search, JsonlFile, UnifiedSearchOptions};

use crate::error::ApiError;
use crate::routes::grep::collect_jsonl_files;
use crate::state::AppState;

/// Split a comma-separated URL parameter into its values.
pub(crate) fn comma_list(param: Option<&str>) -> Vec<String> {
    param
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

/// First second of a "YYYY-MM-DD" day in the local time zone.
pub(crate) fn day_start(date: &str) -> Option<i64> {
    let date = jiff::civil::Date::strptime("%Y-%m-%d", date).ok()?;
    let start = date.to_zoned_datetime(jiff::tz::TimeZone::system()).ok()?;
    Some(start.timestamp().as_second())
}

/// Move the filters typed in a query into `filters` and return the text that is left.
///
/// Reads `project:`, `path:`, `skill:`, `after:` and `before:`; a value with spaces is
/// quoted (`path:"my file.rs"`). A typed project or date replaces the one already set.
/// `after:` includes its day, `before:` ends when its day starts. A filter with no value
/// or an unreadable date stays in the text.
fn take_filters(query: &str, filters: &mut SearchFilters) -> String {
    let mut text = String::new();
    let mut rest = query;
    while !rest.is_empty() {
        let token = rest.trim_start();
        if let Some(length) = take_filter(token, filters) {
            rest = &token[length..];
            continue;
        }
        let space = rest.len() - token.len();
        let end = space + token.find(char::is_whitespace).unwrap_or(token.len());
        text.push_str(&rest[..end]);
        rest = &rest[end..];
    }
    text.trim().to_string()
}

/// Read one filter at the start of `token` and return its length.
fn take_filter(token: &str, filters: &mut SearchFilters) -> Option<usize> {
    let (key, after_key) = token.split_once(':')?;
    let quoted = after_key
        .strip_prefix('"')
        .and_then(|value| value.split_once('"'));
    let (value, value_length) = match quoted {
        Some((value, _)) => (value, value.len() + 2),
        None => {
            let value = after_key.split(char::is_whitespace).next()?;
            (value, value.len())
        }
    };
    if value.is_empty() {
        return None;
    }
    match key {
        "project" => filters.projects = vec![value.to_string()],
        "path" => filters.paths.push(value.to_string()),
        "skill" => filters.skills.push(value.to_string()),
        "after" => filters.after = Some(day_start(value)?),
        "before" => filters.before = Some(day_start(value)? - 1),
        _ => return None,
    }
    Some(key.len() + 1 + value_length)
}

/// List the newest sessions, for a query that holds only filters.
fn newest_sessions(mut files: Vec<JsonlFile>, limit: usize, offset: usize) -> SearchResponse {
    files.sort_by(|a, b| (b.modified_at, &a.session_id).cmp(&(a.modified_at, &b.session_id)));
    SearchResponse {
        query: String::new(),
        total_sessions: files.len(),
        total_matches: 0,
        elapsed_ms: 0.0,
        sessions: files
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|file| SessionHit {
                session_id: file.session_id,
                project: file.project,
                branch: None,
                modified_at: file.modified_at,
                match_count: 0,
                best_score: 0.0,
                top_match: MatchHit {
                    role: "unknown".to_string(),
                    turn_number: 0,
                    snippet: String::new(),
                    timestamp: file.modified_at,
                },
                matches: vec![],
                engines: vec![],
            })
            .collect(),
    }
}

/// Search the sessions that are not in the archive folder.
pub async fn execute_search(
    state: &Arc<AppState>,
    query: &str,
    filters: SearchFilters,
    limit: usize,
    offset: usize,
    skip_snippets: bool,
) -> Result<SearchResponse, ApiError> {
    search_files(state, query, filters, limit, offset, skip_snippets, false).await
}

/// The ONE search function, behind every search entry point.
/// With `include_archive`, it reads the archive folder too.
pub(crate) async fn search_files(
    state: &Arc<AppState>,
    query: &str,
    mut filters: SearchFilters,
    limit: usize,
    offset: usize,
    skip_snippets: bool,
    include_archive: bool,
) -> Result<SearchResponse, ApiError> {
    // 1. Add the filters typed in the query to the ones the caller chose.
    let text = take_filters(query, &mut filters);

    // 2. SQL pre-filter (only if any filters set).
    let session_ids: Option<HashSet<String>> = if !filters.is_empty() {
        Some(
            state
                .db
                .search_prefilter_session_ids(&filters)
                .await
                .map_err(|e| ApiError::Internal(format!("Pre-filter: {e}")))?,
        )
    } else {
        None
    };

    // 3. Collect JSONL files (narrowed by session IDs when filtered).
    let jsonl_files = tokio::task::spawn_blocking(move || {
        collect_jsonl_files(session_ids.as_ref(), include_archive)
    })
    .await
    .map_err(|e| ApiError::Internal(format!("File collection join: {e}")))?
    .unwrap_or_else(|e| {
        tracing::warn!("Failed to collect JSONL files: {e}");
        vec![]
    });

    // 4. Run grep search in spawn_blocking.
    let start = std::time::Instant::now();

    let mut response = tokio::task::spawn_blocking(move || {
        if text.is_empty() {
            return Ok(newest_sessions(jsonl_files, limit, offset));
        }
        let opts = UnifiedSearchOptions {
            query: text,
            scope: None,
            limit,
            offset,
            skip_snippets,
        };
        unified_search(&jsonl_files, &opts).map(|result| result.response)
    })
    .await
    .map_err(|e| {
        let msg = if e.is_panic() {
            let panic_payload = e.into_panic();
            if let Some(s) = panic_payload.downcast_ref::<String>() {
                format!("Search panicked: {s}")
            } else if let Some(s) = panic_payload.downcast_ref::<&str>() {
                format!("Search panicked: {s}")
            } else {
                "Search panicked (unknown payload)".to_string()
            }
        } else {
            format!("Search task failed: {e}")
        };
        tracing::error!("{msg}");
        ApiError::Internal(msg)
    })?
    .map_err(|e| ApiError::Internal(format!("Search failed: {e}")))?;

    response.query = query.to_string();
    response.elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;

    Ok(response)
}
