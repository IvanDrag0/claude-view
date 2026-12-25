//! A session costs the same on every page.

#![cfg(test)]

use std::path::Path;

use claude_view_db::indexer_parallel::{build_index_hints, scan_and_index_all};
use serde_json::{json, Value};

use super::tests_common::*;
use crate::state::AppState;

/// Ten requests of 100,000 tokens each, all of them the kind `usage` names.
fn million_tokens(name: &str, usage: impl Fn(u64) -> Value) -> String {
    let now = jiff::Timestamp::now().to_string();
    (0..10)
        .map(|i| {
            let line = json!({
                "type": "assistant", "timestamp": now, "requestId": format!("req-{name}-{i}"),
                "message": {
                    "id": format!("msg-{name}-{i}"), "model": "claude-opus-5-5",
                    "role": "assistant", "content": [{"type": "text", "text": "ok"}],
                    "usage": usage(100_000),
                },
            });
            format!("{line}\n")
        })
        .collect()
}

/// The API over the transcripts in `claude_dir`, after a scan.
async fn scanned_app(claude_dir: &Path) -> axum::Router {
    let db = test_db().await;
    let hints = build_index_hints(claude_dir);
    scan_and_index_all(claude_dir, &db, &hints, None, |_| {}, |_| {}, || {})
        .await
        .unwrap();
    let state = AppState::new(db);
    state
        .session_catalog
        .rebuild_from_filesystem(&claude_dir.join("projects"), &claude_dir.join("backup"))
        .unwrap();
    crate::routes::api_routes(state)
}

async fn get_json(app: &axum::Router, uri: &str) -> Value {
    let (status, body) = do_get(app.clone(), uri).await;
    assert_eq!(status, 200, "{uri}: {body}");
    serde_json::from_str(&body).unwrap()
}

fn assert_usd(actual: &Value, expected: f64) {
    let usd = actual.as_f64().unwrap_or(f64::NAN);
    assert!((usd - expected).abs() < 1e-6, "{actual} is not {expected}");
}

#[tokio::test]
async fn one_session_one_cost() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("projects").join("-tmp-demo");
    let agents = project.join("sess-1").join("subagents");
    let workflow = agents.join("workflows").join("run-1");
    std::fs::create_dir_all(&workflow).unwrap();
    for (file, name) in [
        (project.join("sess-1.jsonl"), "parent"),
        (agents.join("agent-a.jsonl"), "a"),
        (workflow.join("agent-b.jsonl"), "b"),
    ] {
        let input = |n| json!({"input_tokens": n, "output_tokens": 0});
        std::fs::write(file, million_tokens(name, input)).unwrap();
    }
    let app = scanned_app(tmp.path()).await;

    let list = get_json(&app, "/api/sessions").await;
    let detail = get_json(&app, "/api/sessions/sess-1").await;
    let dashboard = get_json(&app, "/api/stats/ai-generation").await;

    // Opus 5.5 costs 4 USD per million input tokens.
    assert_usd(&list["sessions"][0]["totalCostUsd"], 12.0);
    assert_usd(&detail["totalCostUsd"], 12.0);
    assert_usd(&dashboard["cost"]["totalCostUsd"], 12.0);
}

#[tokio::test]
async fn one_hour_cache_writes_use_their_own_price() {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().join("projects").join("-tmp-demo");
    std::fs::create_dir_all(&project).unwrap();
    let one_hour = |n| {
        json!({
            "input_tokens": 0, "output_tokens": 0, "cache_creation_input_tokens": n,
            "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": n},
        })
    };
    std::fs::write(
        project.join("sess-1.jsonl"),
        million_tokens("parent", one_hour),
    )
    .unwrap();
    let app = scanned_app(tmp.path()).await;

    let contributions = get_json(&app, "/api/contributions?range=all").await;
    assert_usd(&contributions["efficiency"]["totalCost"], 8.0);

    let cost = &get_json(&app, "/api/stats/ai-generation").await["cost"];
    let parts: f64 = [
        "inputCostUsd",
        "outputCostUsd",
        "cacheReadCostUsd",
        "cacheCreationCostUsd",
    ]
    .iter()
    .map(|part| cost[part].as_f64().unwrap())
    .sum();
    assert_usd(&cost["totalCostUsd"], 8.0);
    assert_usd(&cost["totalCostUsd"], parts);
}
