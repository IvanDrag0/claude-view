use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use grep_matcher::Matcher;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::{Searcher, SearcherBuilder, Sink, SinkMatch};

use crate::grep_types::{GrepLineMatch, GrepResponse, GrepSessionHit};

/// Options for a grep search.
pub struct GrepOptions {
    pub pattern: String,
    pub case_sensitive: bool,
    pub whole_word: bool,
    /// Matching lines kept per session; the rest are only counted.
    pub matches_per_session: usize,
}

/// Metadata for one JSONL file to search.
pub struct JsonlFile {
    pub path: PathBuf,
    pub session_id: String,
    pub project: String,
    pub project_path: String,
    pub modified_at: i64,
}

/// Search every JSONL file for a regex pattern using ripgrep core crates, newest first.
pub fn grep_files(files: &[JsonlFile], opts: &GrepOptions) -> Result<GrepResponse, GrepError> {
    if files.is_empty() {
        return Ok(GrepResponse {
            pattern: opts.pattern.clone(),
            total_matches: 0,
            total_sessions: 0,
            elapsed_ms: 0.0,
            truncated: false,
            results: vec![],
        });
    }

    let start = std::time::Instant::now();

    // Validate regex upfront — fail fast on invalid patterns
    RegexMatcherBuilder::new()
        .case_insensitive(!opts.case_sensitive)
        .word(opts.whole_word)
        .build(&opts.pattern)
        .map_err(|e| GrepError::InvalidPattern(e.to_string()))?;

    let mut newest_first: Vec<&JsonlFile> = files.iter().collect();
    newest_first.sort_by_key(|file| (std::cmp::Reverse(file.modified_at), &file.session_id));

    let next_file = AtomicUsize::new(0);
    let session_hits: std::sync::Mutex<Vec<(usize, GrepSessionHit)>> =
        std::sync::Mutex::new(Vec::new());

    let parallelism = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(files.len());

    std::thread::scope(|scope| {
        for _ in 0..parallelism {
            scope.spawn(|| {
                let matcher = RegexMatcherBuilder::new()
                    .case_insensitive(!opts.case_sensitive)
                    .word(opts.whole_word)
                    .build(&opts.pattern)
                    .expect("pattern already validated above");

                loop {
                    let index = next_file.fetch_add(1, Ordering::Relaxed);
                    let Some(file) = newest_first.get(index) else {
                        break;
                    };

                    let mut collector = MatchCollector {
                        matches: Vec::new(),
                        match_count: 0,
                        matcher: &matcher,
                        limit: opts.matches_per_session,
                    };

                    let _ = SearcherBuilder::new()
                        .line_number(true)
                        .build()
                        .search_path(&matcher, &file.path, &mut collector);

                    if collector.match_count > 0 {
                        let hit = GrepSessionHit {
                            session_id: file.session_id.clone(),
                            project: file.project.clone(),
                            project_path: file.project_path.clone(),
                            modified_at: file.modified_at,
                            match_count: collector.match_count,
                            matches: collector.matches,
                        };
                        session_hits.lock().unwrap().push((index, hit));
                    }
                }
            });
        }
    });

    let mut hits = session_hits.into_inner().unwrap();
    hits.sort_by_key(|(index, _)| *index);
    let results: Vec<GrepSessionHit> = hits.into_iter().map(|(_, hit)| hit).collect();

    Ok(GrepResponse {
        pattern: opts.pattern.clone(),
        total_matches: results.iter().map(|hit| hit.match_count).sum(),
        total_sessions: results.len(),
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.0,
        truncated: results
            .iter()
            .any(|hit| hit.match_count > hit.matches.len()),
        results,
    })
}

/// Characters of the line kept on each side of a match.
const CONTEXT_CHARS: usize = 200;

/// Sink implementation that counts every matching line and keeps the first `limit`.
struct MatchCollector<'a, M: Matcher> {
    matches: Vec<GrepLineMatch>,
    match_count: usize,
    matcher: &'a M,
    limit: usize,
}

impl<M: Matcher> Sink for MatchCollector<'_, M> {
    type Error = std::io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        self.match_count += 1;
        if self.matches.len() >= self.limit {
            return Ok(true);
        }

        let line = mat.bytes().trim_ascii_end();
        let (start, end) = match self.matcher.find(line) {
            Ok(Some(m)) => (m.start(), m.end()),
            _ => (0, 0),
        };
        let before = String::from_utf8_lossy(&line[..start]);
        let matched = String::from_utf8_lossy(&line[start..end]);
        let after = String::from_utf8_lossy(&line[end..]);

        let before_from = before
            .char_indices()
            .rev()
            .nth(CONTEXT_CHARS - 1)
            .map_or(0, |(i, _)| i);
        let after_to = after
            .char_indices()
            .nth(CONTEXT_CHARS)
            .map_or(after.len(), |(i, _)| i);
        let before = &before[before_from..];

        // Offsets count characters, not bytes, so non-ASCII content highlights correctly.
        let match_start = before.chars().count();
        self.matches.push(GrepLineMatch {
            line_number: mat.line_number().unwrap_or(0) as usize,
            content: format!("{before}{matched}{}", &after[..after_to]),
            match_start,
            match_end: match_start + matched.chars().count(),
        });

        Ok(true)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum GrepError {
    #[error("Invalid regex pattern: {0}")]
    InvalidPattern(String),
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn create_test_jsonl(dir: &std::path::Path, name: &str, content: &str) -> std::path::PathBuf {
        let path = dir.join(name);
        fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn test_grep_finds_pattern_in_jsonl() {
        let tmp = TempDir::new().unwrap();
        let file = create_test_jsonl(
            tmp.path(),
            "test.jsonl",
            "{\"type\":\"user\",\"message\":\"deploy to production\"}\n\
             {\"type\":\"assistant\",\"message\":\"running deploy script\"}\n\
             {\"type\":\"user\",\"message\":\"check the logs\"}\n",
        );

        let opts = GrepOptions {
            pattern: "deploy".to_string(),
            case_sensitive: false,
            whole_word: false,
            matches_per_session: 100,
        };

        let files = vec![JsonlFile {
            path: file,
            session_id: "test-session".to_string(),
            project: "alpha".to_string(),
            project_path: tmp.path().to_string_lossy().to_string(),
            modified_at: 1000,
        }];

        let result = grep_files(&files, &opts).unwrap();
        assert_eq!(result.total_matches, 2);
        assert_eq!(result.results.len(), 1);
        assert_eq!(result.results[0].matches.len(), 2);
    }

    #[test]
    fn test_grep_case_sensitive() {
        let tmp = TempDir::new().unwrap();
        let file = create_test_jsonl(
            tmp.path(),
            "test.jsonl",
            "{\"message\":\"Deploy\"}\n{\"message\":\"deploy\"}\n",
        );

        let opts = GrepOptions {
            pattern: "Deploy".to_string(),
            case_sensitive: true,
            whole_word: false,
            matches_per_session: 100,
        };

        let files = vec![JsonlFile {
            path: file,
            session_id: "s1".to_string(),
            project: "alpha".to_string(),
            project_path: tmp.path().to_string_lossy().to_string(),
            modified_at: 1000,
        }];

        let result = grep_files(&files, &opts).unwrap();
        assert_eq!(
            result.total_matches, 1,
            "case sensitive should match only 'Deploy'"
        );
    }

    #[test]
    fn test_grep_empty_files_list() {
        let opts = GrepOptions {
            pattern: "test".to_string(),
            case_sensitive: false,
            whole_word: false,
            matches_per_session: 100,
        };

        let result = grep_files(&[], &opts).unwrap();
        assert_eq!(result.total_matches, 0);
        assert_eq!(result.total_sessions, 0);
        assert!(!result.truncated);
    }

    #[test]
    fn test_grep_invalid_pattern() {
        let opts = GrepOptions {
            pattern: "[invalid".to_string(),
            case_sensitive: false,
            whole_word: false,
            matches_per_session: 100,
        };

        let tmp = TempDir::new().unwrap();
        let file = create_test_jsonl(tmp.path(), "test.jsonl", "some content\n");

        let files = vec![JsonlFile {
            path: file,
            session_id: "s1".to_string(),
            project: "alpha".to_string(),
            project_path: tmp.path().to_string_lossy().to_string(),
            modified_at: 1000,
        }];

        let result = grep_files(&files, &opts);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert!(matches!(err, GrepError::InvalidPattern(_)));
    }

    #[test]
    fn test_grep_respects_limit() {
        let tmp = TempDir::new().unwrap();
        let mut content = String::new();
        for i in 0..50 {
            content.push_str(&format!("{{\"line\":{},\"msg\":\"match here\"}}\n", i));
        }
        let file = create_test_jsonl(tmp.path(), "test.jsonl", &content);

        let opts = GrepOptions {
            pattern: "match".to_string(),
            case_sensitive: false,
            whole_word: false,
            matches_per_session: 5,
        };

        let files = vec![JsonlFile {
            path: file,
            session_id: "s1".to_string(),
            project: "alpha".to_string(),
            project_path: tmp.path().to_string_lossy().to_string(),
            modified_at: 1000,
        }];

        let result = grep_files(&files, &opts).unwrap();
        assert!(result.truncated);
        assert_eq!(result.total_matches, 50);
        assert_eq!(result.results[0].matches.len(), 5);
    }

    #[test]
    fn test_grep_multiple_sessions_sorted_by_modified() {
        let tmp = TempDir::new().unwrap();
        let file1 = create_test_jsonl(tmp.path(), "old.jsonl", "{\"msg\":\"deploy old\"}\n");
        let file2 = create_test_jsonl(tmp.path(), "new.jsonl", "{\"msg\":\"deploy new\"}\n");

        let opts = GrepOptions {
            pattern: "deploy".to_string(),
            case_sensitive: false,
            whole_word: false,
            matches_per_session: 100,
        };

        let files = vec![
            JsonlFile {
                path: file1,
                session_id: "old-session".to_string(),
                project: "alpha".to_string(),
                project_path: tmp.path().to_string_lossy().to_string(),
                modified_at: 1000,
            },
            JsonlFile {
                path: file2,
                session_id: "new-session".to_string(),
                project: "alpha".to_string(),
                project_path: tmp.path().to_string_lossy().to_string(),
                modified_at: 2000,
            },
        ];

        let result = grep_files(&files, &opts).unwrap();
        assert_eq!(result.total_sessions, 2);
        // Should be sorted newest first
        assert_eq!(result.results[0].session_id, "new-session");
        assert_eq!(result.results[1].session_id, "old-session");
    }

    #[test]
    fn test_grep_no_matches() {
        let tmp = TempDir::new().unwrap();
        let file = create_test_jsonl(tmp.path(), "test.jsonl", "{\"msg\":\"hello world\"}\n");

        let opts = GrepOptions {
            pattern: "nonexistent_pattern_xyz".to_string(),
            case_sensitive: false,
            whole_word: false,
            matches_per_session: 100,
        };

        let files = vec![JsonlFile {
            path: file,
            session_id: "s1".to_string(),
            project: "alpha".to_string(),
            project_path: tmp.path().to_string_lossy().to_string(),
            modified_at: 1000,
        }];

        let result = grep_files(&files, &opts).unwrap();
        assert_eq!(result.total_matches, 0);
        assert_eq!(result.total_sessions, 0);
        assert!(result.results.is_empty());
    }
}
