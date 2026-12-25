use claude_view_search::unified::{unified_search, SearchEngine, UnifiedSearchOptions};
use claude_view_search::{JsonlFile, SearchResponse};
use std::fs;
use tempfile::TempDir;

fn make_jsonl_file(
    dir: &std::path::Path,
    session_id: &str,
    content: &str,
    modified_at: i64,
) -> JsonlFile {
    let path = dir.join(format!("{session_id}.jsonl"));
    fs::write(&path, content).unwrap();
    JsonlFile {
        path,
        session_id: session_id.to_string(),
        project: "integration-test".to_string(),
        project_path: dir.to_string_lossy().to_string(),
        modified_at,
    }
}

#[test]
fn test_session_search_uses_grep() {
    let tmp = TempDir::new().unwrap();
    let files = vec![make_jsonl_file(
        tmp.path(),
        "s1",
        "{\"content\":\"deploy to production\"}\n",
        1710000000,
    )];

    let opts = UnifiedSearchOptions {
        query: "deploy".to_string(),
        scope: None,
        limit: 10,
        offset: 0,
        skip_snippets: false,
    };

    let result = unified_search(&files, &opts).unwrap();
    assert_eq!(result.response.total_sessions, 1);
    assert_eq!(result.engine, SearchEngine::Grep);
    assert_eq!(result.response.sessions[0].engines, vec!["grep"]);
}

/// CJK works via grep over the raw JSONL line.
#[test]
fn test_cjk_grep_search() {
    let tmp = TempDir::new().unwrap();
    let files = vec![make_jsonl_file(
        tmp.path(),
        "s1",
        "{\"content\":\"自動部署到生產環境完成\"}\n",
        1710000000,
    )];

    let opts = UnifiedSearchOptions {
        query: "部署".to_string(),
        scope: None,
        limit: 10,
        offset: 0,
        skip_snippets: false,
    };

    let result = unified_search(&files, &opts).unwrap();
    assert_eq!(result.response.total_sessions, 1);
    assert_eq!(result.engine, SearchEngine::Grep);
    assert!(result.response.sessions[0]
        .engines
        .contains(&"grep".to_string()));
}

/// Results sorted by recency (modified_at DESC).
#[test]
fn test_grep_sorted_by_recency() {
    let tmp = TempDir::new().unwrap();
    let files = vec![
        make_jsonl_file(
            tmp.path(),
            "s-old",
            "{\"content\":\"deploy\"}\n",
            1710000000,
        ),
        make_jsonl_file(
            tmp.path(),
            "s-new",
            "{\"content\":\"deploy\"}\n",
            1710099999,
        ),
    ];

    let opts = UnifiedSearchOptions {
        query: "deploy".to_string(),
        scope: None,
        limit: 10,
        offset: 0,
        skip_snippets: false,
    };

    let result = unified_search(&files, &opts).unwrap();
    assert_eq!(result.engine, SearchEngine::Grep);
    assert_eq!(result.response.sessions.len(), 2);
    assert_eq!(result.response.sessions[0].session_id, "s-new");
    assert_eq!(result.response.sessions[1].session_id, "s-old");
}

fn search(files: &[JsonlFile], query: &str, limit: usize) -> SearchResponse {
    let opts = UnifiedSearchOptions {
        query: query.to_string(),
        scope: None,
        limit,
        offset: 0,
        skip_snippets: false,
    };
    unified_search(files, &opts).unwrap().response
}

#[test]
fn common_word_returns_newest_sessions() {
    let tmp = TempDir::new().unwrap();
    let content = "{\"content\":\"deploy\"}\n".repeat(4);
    let files: Vec<JsonlFile> = (0..300)
        .map(|i| make_jsonl_file(tmp.path(), &format!("s{i:03}"), &content, 1710000000 + i))
        .collect();

    for _ in 0..5 {
        let response = search(&files, "deploy", 5);
        let ids: Vec<&str> = response
            .sessions
            .iter()
            .map(|s| s.session_id.as_str())
            .collect();
        assert_eq!(ids, ["s299", "s298", "s297", "s296", "s295"]);
        assert_eq!(response.total_sessions, 300);
        assert_eq!(response.total_matches, 1200);
    }
}

#[test]
fn finds_windows_path_and_quoted_phrase() {
    let tmp = TempDir::new().unwrap();
    let line = r#"{"content":"open C:\\Work\\me and say \"hello world\" now"}"#;
    let files = [make_jsonl_file(tmp.path(), "s1", line, 1710000000)];

    for query in [r"C:\Work\me", r#"say "hello world""#] {
        assert_eq!(search(&files, query, 5).total_sessions, 1, "query: {query}");
    }
}

#[test]
fn snippet_shows_the_match() {
    let tmp = TempDir::new().unwrap();
    // Multi-byte text around the match: the cut must fall on character boundaries.
    let filler = "\u{e9}".repeat(1000);
    let line = format!("{{\"content\":\"{filler}needle{filler}\"}}\n");
    let files = [make_jsonl_file(tmp.path(), "s1", &line, 1710000000)];

    let snippet = &search(&files, "needle", 5).sessions[0].top_match.snippet;
    assert!(
        snippet.contains("\u{e9}<mark>needle</mark>\u{e9}"),
        "got: {snippet}"
    );
}
