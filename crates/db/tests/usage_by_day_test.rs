//! Tokens, cost and changed lines count on the day of the request or edit, not on
//! the day of the session's last message.

use claude_view_db::indexer_parallel::{build_index_hints, scan_and_index_all};
use claude_view_db::{Database, TimeRange};
use jiff::{civil::Date, tz::TimeZone, Timestamp, ToSpan};

const PROJECT: &str = "-tmp-demo";

fn days_ago(days: i64) -> Date {
    let today = TimeZone::UTC.to_datetime(Timestamp::now()).date();
    today - days.days()
}

/// One request at 12:00 UTC of `day`, below the price step at 200,000 tokens.
fn request(day: Date, id: &str, input: u64, output: u64) -> String {
    format!(
        r#"{{"type":"assistant","timestamp":"{day}T12:00:00Z","requestId":"req-{id}","message":{{"id":"msg-{id}","model":"claude-opus-4-6","role":"assistant","content":[{{"type":"text","text":"ok"}}],"usage":{{"input_tokens":{input},"output_tokens":{output}}}}}}}"#
    ) + "\n"
}

#[tokio::test]
async fn resumed_session_keeps_each_day() {
    let tmp = tempfile::tempdir().unwrap();
    let db = Database::new_in_memory().await.unwrap();
    let (first, last) = (days_ago(9), days_ago(1));
    let project = tmp.path().join("projects").join(PROJECT);
    std::fs::create_dir_all(&project).unwrap();
    let transcript: String = (0..10)
        .map(|i| request(first, &format!("first-{i}"), 100_000, 0))
        .chain([request(last, "last", 800, 200)])
        .collect();
    std::fs::write(project.join("sess-1.jsonl"), transcript).unwrap();
    let hints = build_index_hints(tmp.path());
    scan_and_index_all(tmp.path(), &db, &hints, None, |_| {}, |_| {}, || {})
        .await
        .unwrap();
    db.generate_missing_snapshots(30).await.unwrap();

    for project in [None, Some(PROJECT)] {
        let trend = db
            .get_contribution_trend(TimeRange::Month, None, None, project, None)
            .await
            .unwrap();
        let days: Vec<_> = trend
            .iter()
            .filter(|day| day.tokens_used + day.cost_cents + day.sessions > 0)
            .map(|day| {
                (
                    day.date.clone(),
                    day.tokens_used,
                    day.cost_cents,
                    day.sessions,
                )
            })
            .collect();
        // 5 USD per million input tokens and 25 per million output tokens.
        assert_eq!(
            days,
            [
                (first.to_string(), 1_000_000, 500, 0),
                (last.to_string(), 1_000, 1, 1),
            ],
            "project {project:?}"
        );
    }

    // Four days around the last request, compared with the four before: neither
    // holds the first one. Then the same around the first request.
    let noon = |day: Date| TimeZone::UTC.to_timestamp(day.at(12, 0, 0, 0)).unwrap();
    for (day, tokens) in [(last, 1_000), (first, 1_000_000)] {
        let at = noon(day).as_second();
        let trends = db
            .get_trends_with_range(at - 2 * 86_400, at + 2 * 86_400, None, None)
            .await
            .unwrap();
        assert_eq!(trends.total_tokens.current, tokens);
        assert_eq!(trends.total_tokens.previous, 0);
    }
}

#[tokio::test]
async fn moved_usage_is_not_counted_twice() {
    let db = Database::new_in_memory().await.unwrap();
    let day = days_ago(2).to_string();
    db.upsert_snapshot(&day, None, None, 1, 0, 0, 0, 0, 0, 1_001_000, 501, 0)
        .await
        .unwrap();

    db.generate_missing_snapshots(5).await.unwrap();

    let rows: Vec<String> = sqlx::query_scalar("SELECT date FROM contribution_snapshots")
        .fetch_all(db.pool())
        .await
        .unwrap();
    assert!(rows.is_empty(), "old rows left: {rows:?}");
}
