//! A session that is resumed days later counts each day's usage on that day, in the
//! reports, the AI generation figures and the rollups.

use std::io::Write;
use std::path::Path;

use claude_view_db::indexer_parallel::{
    build_index_hints, reindex_session_file, scan_and_index_all,
};
use claude_view_db::stage_c::full_rebuild_from_session_stats;
use claude_view_db::Database;

const DAY: i64 = 86_400;

/// Midnight UTC of the day `days` before today.
fn days_ago(days: i64) -> i64 {
    let now = jiff::Timestamp::now().as_second();
    now - now % DAY - days * DAY
}

/// `count` requests of `input` tokens each, at 12:00 UTC of the day.
fn requests(day: i64, model: &str, count: usize, input: u64) -> String {
    let at = jiff::Timestamp::from_second(day + DAY / 2).unwrap();
    (0..count)
        .map(|i| {
            let id = format!("{model}-{day}-{i}");
            format!(
                r#"{{"type":"assistant","timestamp":"{at}","requestId":"req-{id}","message":{{"id":"msg-{id}","model":"{model}","role":"assistant","content":[{{"type":"text","text":"ok"}}],"usage":{{"input_tokens":{input},"output_tokens":0}}}}}}"#
            ) + "\n"
        })
        .collect()
}

/// Store a session with 1,000,000 tokens on `first`, on two models, that is resumed on
/// `last` with 1,000 more.
async fn index_resumed_session(claude_dir: &Path, db: &Database, first: i64, last: i64) {
    let project = claude_dir.join("projects").join("-tmp-demo");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join("sess-1.jsonl");
    let content = requests(first, "claude-fable-5", 5, 100_000)
        + &requests(first, "claude-sonnet-4-6", 5, 100_000);
    std::fs::write(&path, content).unwrap();
    let hints = build_index_hints(claude_dir);
    scan_and_index_all(claude_dir, db, &hints, None, |_| {}, |_| {}, || {})
        .await
        .unwrap();

    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(requests(last, "claude-fable-5", 1, 1_000).as_bytes())
        .unwrap();
    assert!(reindex_session_file(db, &path).await.unwrap());
}

#[tokio::test]
async fn reports_count_usage_on_its_day() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::new_in_memory().await.unwrap();
    let (first, last) = (days_ago(9), days_ago(1));
    index_resumed_session(tmp.path(), &db, first, last).await;

    // 500,000 tokens at 10 USD and 500,000 at 3 USD per million; then 1,000 at 10 USD.
    for (from, to, sessions, tokens, cost, cents) in [
        (first, first + DAY - 1, 1, 1_000_000, 6.5, 650),
        (last, last + DAY - 1, 0, 1_000, 0.01, 1),
        (first, last + DAY - 1, 1, 1_001_000, 6.51, 651),
    ] {
        let preview = db.get_report_preview(from, to).await.unwrap();
        assert_eq!(preview.session_count, sessions);
        assert_eq!(preview.total_cost_cents, cents);
        assert!(!preview.has_unpriced_usage);
        let totals = db.get_token_totals_in_range(from, to).await.unwrap();
        assert_eq!(totals, (tokens, 0));

        let range = (Some(from), Some(to));
        let stats = db
            .get_ai_generation_stats(range.0, range.1, None, None)
            .await
            .unwrap();
        assert_eq!(stats.total_input_tokens, tokens);
        let by_model: i64 = stats.tokens_by_model.iter().map(|m| m.input_tokens).sum();
        assert_eq!(by_model, tokens);
        let by_project: i64 = stats.tokens_by_project.iter().map(|p| p.input_tokens).sum();
        assert_eq!(by_project, tokens);
        let models = db
            .get_per_model_token_breakdown(range.0, range.1, None, None)
            .await
            .unwrap();
        let model_cost: f64 = models.iter().map(|m| m.cost.as_ref().unwrap().input).sum();
        assert!(
            (model_cost - cost).abs() < 1e-9,
            "{model_cost} is not {cost}"
        );
    }
}

/// `(day, sessions, tokens)` of every row of a daily rollup table.
async fn daily_rows(db: &Database, table: &str) -> Vec<(i64, i64, i64)> {
    let sql = format!("SELECT period_start, session_count, total_tokens FROM {table} ORDER BY 1");
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_all(db.pool())
        .await
        .unwrap()
}

#[tokio::test]
async fn rollups_count_tokens_on_their_day() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::new_in_memory().await.unwrap();
    let (first, last) = (days_ago(9), days_ago(1));
    index_resumed_session(tmp.path(), &db, first, last).await;

    let expected = [(first, 0, 1_000_000), (last, 1, 1_000)];
    for rebuilt in [false, true] {
        if rebuilt {
            full_rebuild_from_session_stats(db.pool()).await.unwrap();
        }
        for table in [
            "daily_global_stats",
            "daily_project_stats",
            "daily_model_stats",
        ] {
            assert_eq!(
                daily_rows(&db, table).await,
                expected,
                "{table}, rebuilt: {rebuilt}"
            );
        }
    }
}
