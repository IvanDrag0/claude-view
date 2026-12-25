//! `indexer_parallel` alone stores what a transcript says, and a session is its
//! own transcript plus all its agents.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};

use claude_view_core::pricing::TokenUsage;
use claude_view_db::indexer_parallel::{
    build_index_hints, reindex_session_file, scan_and_index_all,
};
use claude_view_db::Database;

const MODEL: &str = "claude-opus-4-6";

/// One assistant message: `input` tokens and one call of `tool`.
fn request(id: &str, input: u64, tool: &str) -> String {
    format!(
        r#"{{"type":"assistant","timestamp":"2026-04-18T10:30:00Z","requestId":"req-{id}","message":{{"id":"msg-{id}","model":"{MODEL}","role":"assistant","content":[{{"type":"tool_use","id":"tool-{id}","name":"{tool}","input":{{"file_path":"/tmp/{id}.rs"}}}}],"usage":{{"input_tokens":{input},"output_tokens":0}}}}}}"#
    ) + "\n"
}

fn write_session(claude_dir: &Path, session_id: &str, content: &str) -> PathBuf {
    let project = claude_dir.join("projects").join("-tmp-demo");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{session_id}.jsonl"));
    std::fs::write(&path, content).unwrap();
    path
}

async fn run_scan(claude_dir: &Path, db: &Database) {
    let hints = build_index_hints(claude_dir);
    scan_and_index_all(claude_dir, db, &hints, None, |_| {}, |_| {}, || {})
        .await
        .unwrap();
}

/// Per-model input tokens and invocation counts of the one stored session.
async fn stored_breakdowns(db: &Database) -> (HashMap<String, u64>, HashMap<String, u64>) {
    let (models, invocations): (String, String) =
        sqlx::query_as("SELECT per_model_tokens_json, invocation_counts FROM session_stats")
            .fetch_one(db.pool())
            .await
            .unwrap();
    let models: HashMap<String, TokenUsage> = serde_json::from_str(&models).unwrap();
    (
        models
            .into_iter()
            .map(|(model, usage)| (model, usage.input_tokens))
            .collect(),
        serde_json::from_str(&invocations).unwrap(),
    )
}

#[tokio::test]
async fn live_update_keeps_subagent_totals() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::new_in_memory().await.unwrap();
    let parent = write_session(tmp.path(), "sess-1", &request("1", 100, "Read"));
    let agents = parent.with_extension("").join("subagents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("agent-a.jsonl"), request("a", 1000, "Edit")).unwrap();
    run_scan(tmp.path(), &db).await;

    std::fs::OpenOptions::new()
        .append(true)
        .open(&parent)
        .unwrap()
        .write_all(request("2", 10, "Bash").as_bytes())
        .unwrap();
    assert!(reindex_session_file(&db, &parent).await.unwrap());

    let totals: (i64, i64, i64, i64) = sqlx::query_as(
        "SELECT total_input_tokens, tool_counts_read, tool_counts_edit, tool_call_count
         FROM session_stats",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(totals, (1110, 1, 1, 3));
    let (models, invocations) = stored_breakdowns(&db).await;
    assert_eq!(models, HashMap::from([(MODEL.to_string(), 1110)]));
    assert_eq!(
        invocations,
        HashMap::from(["Read", "Edit", "Bash"].map(|tool| (tool.to_string(), 1)))
    );
}

#[tokio::test]
async fn first_start_fills_model_and_tool_counts() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::new_in_memory().await.unwrap();
    let path = write_session(tmp.path(), "sess-old", &request("1", 100, "Read"));
    let two_days_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(48 * 3600);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(two_days_ago)
        .unwrap();

    run_scan(tmp.path(), &db).await;

    let (models, invocations) = stored_breakdowns(&db).await;
    assert_eq!(models, HashMap::from([(MODEL.to_string(), 100)]));
    assert_eq!(invocations, HashMap::from([("Read".to_string(), 1)]));
}
