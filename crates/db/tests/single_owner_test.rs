//! `indexer_parallel` alone stores what a transcript says, and a session is its
//! own transcript plus all its agents.

use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use claude_view_core::pricing::TokenUsage;
use claude_view_db::fold::run_fold_batch;
use claude_view_db::indexer_parallel::{
    build_index_hints, prune_indexer_state, reindex_session_file, scan_and_index_all,
};
use claude_view_db::stage_c::{full_rebuild_from_session_stats, run_drain_batch};
use claude_view_db::Database;
use serde_json::json;
use tokio::runtime::Handle;

const MODEL: &str = "claude-opus-4-6";

/// One assistant message: `input` tokens and one call of `tool`.
fn request(id: &str, input: u64, tool: &str) -> String {
    request_on("2026-04-18", id, input, tool)
}

fn request_on(day: &str, id: &str, input: u64, tool: &str) -> String {
    format!(
        r#"{{"type":"assistant","timestamp":"{day}T10:30:00Z","requestId":"req-{id}","message":{{"id":"msg-{id}","model":"{MODEL}","role":"assistant","content":[{{"type":"tool_use","id":"tool-{id}","name":"{tool}","input":{{"file_path":"/tmp/{id}.rs"}}}}],"usage":{{"input_tokens":{input},"output_tokens":0}}}}}}"#
    ) + "\n"
}

fn write_session(claude_dir: &Path, session_id: &str, content: &str) -> PathBuf {
    let project = claude_dir.join("projects").join("-tmp-demo");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{session_id}.jsonl"));
    std::fs::write(&path, content).unwrap();
    path
}

fn append(path: &Path, line: &str) {
    std::fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(line.as_bytes())
        .unwrap();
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

/// Every rollup row as `table|period|key|sessions|tokens|prompts|duration|duration count`.
async fn rollups(db: &Database) -> Vec<String> {
    let mut rows = Vec::new();
    for bucket in ["daily", "weekly", "monthly"] {
        for (dimension, key) in [
            ("global", "''"),
            ("project", "project_id"),
            ("branch", "project_id || '/' || branch"),
            ("model", "model_id"),
        ] {
            let sql = format!(
                "SELECT concat_ws('|', '{bucket}_{dimension}', period_start, {key}, session_count,
                        total_tokens, prompt_count, duration_sum_ms, duration_count)
                 FROM {bucket}_{dimension}_stats ORDER BY 1"
            );
            let table: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_all(db.pool())
                .await
                .unwrap();
            rows.extend(table);
        }
    }
    rows
}

/// `(day, sessions, tokens)` of the daily totals.
async fn daily_totals(db: &Database) -> Vec<(String, i64, i64)> {
    sqlx::query_as(
        "SELECT date(period_start, 'unixepoch'), session_count, total_tokens
         FROM daily_global_stats ORDER BY 1",
    )
    .fetch_all(db.pool())
    .await
    .unwrap()
}

fn day(date: &str, sessions: i64, tokens: i64) -> (String, i64, i64) {
    (date.to_string(), sessions, tokens)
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

    append(&parent, &request("2", 10, "Bash"));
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

#[tokio::test]
async fn appends_do_not_inflate_rollups() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::new_in_memory().await.unwrap();
    let moved = write_session(tmp.path(), "sess-1", &request("1", 100, "Read"));
    write_session(tmp.path(), "sess-2", &request("2", 100, "Read"));
    run_scan(tmp.path(), &db).await;

    for (date, id) in [
        ("2026-04-18", "3"),
        ("2026-04-18", "4"),
        ("2026-04-19", "5"),
    ] {
        append(&moved, &request_on(date, id, 10, "Read"));
        assert!(reindex_session_file(&db, &moved).await.unwrap());
    }

    assert_eq!(
        daily_totals(&db).await,
        [day("2026-04-18", 1, 100), day("2026-04-19", 1, 130)]
    );
    let incremental = rollups(&db).await;
    full_rebuild_from_session_stats(db.pool()).await.unwrap();
    assert_eq!(rollups(&db).await, incremental);
}

#[tokio::test]
async fn archiving_updates_todays_rollups() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Arc::new(Database::new_in_memory().await.unwrap());
    let archived = write_session(tmp.path(), "sess-1", &request("1", 100, "Read"));
    write_session(tmp.path(), "sess-2", &request("2", 30, "Read"));
    run_scan(tmp.path(), &db).await;
    full_rebuild_from_session_stats(db.pool()).await.unwrap();
    let before = rollups(&db).await;

    db.archive_session("sess-1").await.unwrap().unwrap();
    run_fold_batch(db.clone()).await.unwrap();
    run_drain_batch(db.clone()).await.unwrap();
    assert_eq!(daily_totals(&db).await, [day("2026-04-18", 1, 30)]);

    // The next start does not add the archived session back.
    let without_archived = rollups(&db).await;
    full_rebuild_from_session_stats(db.pool()).await.unwrap();
    assert_eq!(rollups(&db).await, without_archived);

    let path = archived.to_str().unwrap();
    assert!(db.unarchive_session("sess-1", path).await.unwrap());
    run_fold_batch(db.clone()).await.unwrap();
    run_drain_batch(db.clone()).await.unwrap();
    assert_eq!(rollups(&db).await, before);
}

#[tokio::test(flavor = "multi_thread")]
async fn first_scan_fills_rollups_after_or_during_the_startup_rebuild() {
    let tmp = tempfile::tempdir().unwrap();
    // Two write transactions of the scan, 200 sessions in the first.
    for i in 0..250 {
        let id = i.to_string();
        write_session(tmp.path(), &format!("sess-{id}"), &request(&id, 10, "Read"));
    }
    let expected = [day("2026-04-18", 250, 2500)];

    let after = Database::new(&tmp.path().join("after.db")).await.unwrap();
    full_rebuild_from_session_stats(after.pool()).await.unwrap();
    run_scan(tmp.path(), &after).await;
    assert_eq!(daily_totals(&after).await, expected);

    let during = Database::new(&tmp.path().join("during.db")).await.unwrap();
    // The scan reports the first session when its first transaction is committed, and
    // waits for this rebuild before it begins the second.
    let (pool, rebuilt) = (during.pool().clone(), Arc::new(OnceLock::new()));
    let seen = rebuilt.clone();
    let rebuild_once = move |_: &str| {
        seen.get_or_init(|| {
            let rebuild = full_rebuild_from_session_stats(&pool);
            tokio::task::block_in_place(|| Handle::current().block_on(rebuild))
                .unwrap()
                .rows_observed
        });
    };
    let hints = build_index_hints(tmp.path());
    scan_and_index_all(
        tmp.path(),
        &during,
        &hints,
        None,
        rebuild_once,
        |_| {},
        || {},
    )
    .await
    .unwrap();
    assert_eq!(rebuilt.get(), Some(&200));
    assert_eq!(daily_totals(&during).await, expected);
}

#[tokio::test]
async fn factory_reset_does_not_double_the_totals() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::new_in_memory().await.unwrap();
    write_session(tmp.path(), "sess-reset", &request("a", 100, "Read"));
    run_scan(tmp.path(), &db).await;
    let before = rollups(&db).await;

    db.reset_all_data().await.unwrap();
    run_scan(tmp.path(), &db).await;

    assert_eq!(rollups(&db).await, before);
}

#[tokio::test]
async fn deleted_transcript_keeps_its_stats() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::new_in_memory().await.unwrap();
    let deleted = write_session(tmp.path(), "sess-1", &request("1", 100, "Read"));
    let kept = write_session(tmp.path(), "sess-2", &request("2", 30, "Read"));
    run_scan(tmp.path(), &db).await;
    let (deleted_path, kept_path) = (deleted.to_str().unwrap(), kept.to_str().unwrap());
    for path in [deleted_path, kept_path] {
        db.update_indexer_state(path, 1, 1).await.unwrap();
    }
    let stored = db.get_session_by_id("sess-1").await.unwrap().unwrap();
    let dashboard = db.get_dashboard_stats(None, None).await.unwrap();
    let totals = rollups(&db).await;

    std::fs::remove_file(&deleted).unwrap();
    prune_indexer_state(&db).await.unwrap();

    let row = db.get_session_by_id("sess-1").await.unwrap();
    assert_eq!(json!(row), json!(stored));
    let after = db.get_dashboard_stats(None, None).await.unwrap();
    assert_eq!(json!(after), json!(dashboard));
    assert_eq!(rollups(&db).await, totals);
    let states = db.get_all_indexer_states().await.unwrap();
    assert_eq!(states.keys().collect::<Vec<_>>(), [kept_path]);
}

#[tokio::test]
async fn workflow_agents_are_counted() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::new_in_memory().await.unwrap();
    // 1,000,000 tokens in requests that stay below the price step at 200,000.
    let million = |name: &str| -> String {
        (0..10)
            .map(|i| request(&format!("{name}-{i}"), 100_000, "Read"))
            .collect()
    };
    write_session(tmp.path(), "alone", &million("alone"));
    let parent = write_session(tmp.path(), "with-agents", &million("parent"));
    let agents = parent.with_extension("").join("subagents");
    let workflow = agents.join("workflows").join("run-1");
    std::fs::create_dir_all(&workflow).unwrap();
    std::fs::write(agents.join("agent-a.jsonl"), million("a")).unwrap();
    std::fs::write(workflow.join("agent-b.jsonl"), million("b")).unwrap();
    std::fs::write(workflow.join("journal.jsonl"), million("journal")).unwrap();

    run_scan(tmp.path(), &db).await;

    let stored: Vec<(i64, f64)> = sqlx::query_as(
        "SELECT total_input_tokens, total_cost_usd FROM session_stats ORDER BY session_id",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    let [(_, one_cost), (tokens, cost)] = stored[..] else {
        panic!("two sessions expected, got {stored:?}");
    };
    assert_eq!(tokens, 3_000_000);
    assert!(one_cost > 0.0);
    assert!(
        (cost - 3.0 * one_cost).abs() < 1e-6,
        "{cost} is not 3 x {one_cost}"
    );
}

#[tokio::test]
async fn haiku_long_prompt_costs_the_higher_rate() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::new_in_memory().await.unwrap();
    let haiku = |id: &str, input| request(id, input, "Read").replace(MODEL, "claude-haiku-5-5");
    write_session(tmp.path(), "one-long", &haiku("1", 200_000));
    let short = haiku("2", 100_000) + &haiku("3", 100_000);
    write_session(tmp.path(), "two-short", &short);

    run_scan(tmp.path(), &db).await;

    let costs: Vec<(String, f64, f64)> = sqlx::query_as(
        "SELECT session_id, ROUND(total_cost_usd, 9), ROUND(input_cost_usd, 9)
         FROM session_stats JOIN session_usage USING (session_id) ORDER BY session_id",
    )
    .fetch_all(db.pool())
    .await
    .unwrap();
    assert_eq!(
        costs,
        [
            ("one-long".to_string(), 0.10, 0.10),
            ("two-short".to_string(), 0.02, 0.02)
        ]
    );
}

/// One Edit on one model and an agent of the next day on another, with cached tokens.
fn write_mixed_session(claude_dir: &Path) -> PathBuf {
    let with_cache = |line: String| {
        line.replace(
            r#""output_tokens":0"#,
            r#""output_tokens":50,"cache_read_input_tokens":5000,"cache_creation_input_tokens":300,"cache_creation":{"ephemeral_5m_input_tokens":100,"ephemeral_1h_input_tokens":200}"#,
        )
    };
    let edit = request("1", 100, "Edit").replace(
        r#""file_path""#,
        r#""old_string":"a","new_string":"b\nc","file_path""#,
    );
    let parent = write_session(claude_dir, "sess-1", &with_cache(edit));
    let agents = parent.with_extension("").join("subagents");
    std::fs::create_dir_all(&agents).unwrap();
    let agent = request_on("2026-04-19", "a", 1000, "Read").replace(MODEL, "claude-sonnet-4-6");
    std::fs::write(agents.join("agent-a.jsonl"), with_cache(agent)).unwrap();
    parent
}

/// Tokens, changed lines and the cost in billionths of a dollar.
type Sums = (i64, i64, i64, i64, i64, i64, i64);

async fn session_sums(db: &Database) -> Sums {
    sqlx::query_as(
        "SELECT SUM(total_input_tokens), SUM(total_output_tokens), SUM(cache_read_tokens),
                SUM(cache_creation_tokens), SUM(ai_lines_added), SUM(ai_lines_removed),
                CAST(ROUND(1e9 * SUM(total_cost_usd)) AS INTEGER)
         FROM session_stats",
    )
    .fetch_one(db.pool())
    .await
    .unwrap()
}

async fn usage_sums(db: &Database) -> Sums {
    sqlx::query_as(
        "SELECT SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens),
                SUM(cache_creation_tokens), SUM(ai_lines_added), SUM(ai_lines_removed),
                CAST(ROUND(1e9 * SUM(input_cost_usd + output_cost_usd + cache_read_cost_usd
                                     + cache_creation_cost_usd)) AS INTEGER)
         FROM session_usage",
    )
    .fetch_one(db.pool())
    .await
    .unwrap()
}

/// `(time, model, input tokens)` of every usage row.
async fn usage_rows(db: &Database) -> Vec<(String, String, i64)> {
    sqlx::query_as(
        "SELECT datetime(usage_at, 'unixepoch'), model_id, input_tokens
         FROM session_usage ORDER BY 1, 2, 3",
    )
    .fetch_all(db.pool())
    .await
    .unwrap()
}

fn usage_row(at: &str, model: &str, input: i64) -> (String, String, i64) {
    (at.to_string(), model.to_string(), input)
}

#[tokio::test]
async fn usage_rows_add_up_to_the_session() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::new_in_memory().await.unwrap();
    let parent = write_mixed_session(tmp.path());
    run_scan(tmp.path(), &db).await;
    append(&parent, &request("2", 10, "Bash"));
    assert!(reindex_session_file(&db, &parent).await.unwrap());

    let usage = usage_sums(&db).await;
    assert_eq!(usage, session_sums(&db).await);
    // 6,925,000 for the session itself and 6,825,000 for its agent.
    assert_eq!(usage, (1110, 100, 10_000, 600, 2, 1, 13_750_000));
    assert_eq!(
        usage_rows(&db).await,
        [
            usage_row("2026-04-18 10:30:00", "", 0),
            usage_row("2026-04-18 10:30:00", MODEL, 110),
            usage_row("2026-04-19 10:30:00", "claude-sonnet-4-6", 1000),
        ]
    );
}

#[tokio::test]
async fn sessions_without_a_transcript_keep_their_usage() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::new_in_memory().await.unwrap();
    let mixed = write_mixed_session(tmp.path());
    // Together over the 100,000 tokens of a long prompt, each below it.
    let haiku = (request("h1", 60_000, "Read") + &request("h2", 60_000, "Read"))
        .replace(MODEL, "claude-haiku-5-5");
    let old = write_session(tmp.path(), "sess-2", &haiku);
    write_session(tmp.path(), "sess-empty", &request("e", 0, "Read"));
    run_scan(tmp.path(), &db).await;
    let stored = session_sums(&db).await;
    std::fs::remove_file(&mixed).unwrap();
    std::fs::remove_file(&old).unwrap();
    for sql in [
        "DELETE FROM session_usage",
        // A row of an older version, without tokens per model.
        "UPDATE session_stats SET per_model_tokens_json = '{}' WHERE session_id = 'sess-2'",
    ] {
        sqlx::query(sql).execute(db.pool()).await.unwrap();
    }

    run_scan(tmp.path(), &db).await;

    assert_eq!(usage_sums(&db).await, stored);
    assert_eq!(session_sums(&db).await, stored);
    let filled = usage_rows(&db).await;
    assert_eq!(
        filled,
        [
            usage_row("2026-04-18 10:30:00", "", 0),
            usage_row("2026-04-18 10:30:00", "claude-haiku-5-5", 120_000),
            usage_row("2026-04-18 10:30:00", MODEL, 100),
            usage_row("2026-04-18 10:30:00", "claude-sonnet-4-6", 1000),
        ]
    );
    run_scan(tmp.path(), &db).await;
    assert_eq!(usage_rows(&db).await, filled);
    assert_eq!(session_sums(&db).await, stored);
}
