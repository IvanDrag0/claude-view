//! End-to-end test for the indexer_v2 shadow pipeline.
//!
//! Drives `spawn_shadow_indexer_with_root` against a tempdir to verify
//! the full wire-up: write a JSONL file → fsnotify watcher fires →
//! the next tick reads the session again → `session_stats` row appears
//! with the right shape.
//!
//! ## Why `#[ignore]`'d (run on demand)
//!
//! These tests depend on real macOS `FSEvents` / Linux `inotify`
//! delivery. Under nextest's heavy parallelism (workspace test runs
//! ~30 tests concurrently across the FSEvents kernel queue), event
//! delivery latency for any one watcher can blow past 15 s. The same
//! tests pass reliably under isolation:
//!
//! ```bash
//! ./scripts/cq test -p claude-view-db --test indexer_v2_shadow_e2e \
//!     -- --ignored
//! ```
//!
//! Run them whenever you touch the orchestrator or the watcher.
//!
//! Hermetic: tempdirs only. Nothing under `~/.claude-view/` or
//! `~/.claude/` is touched.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use claude_view_db::indexer_v2::spawn_shadow_indexer_with_root;
use claude_view_db::Database;

/// Smallest valid JSONL the parser will accept — one user line with a
/// timestamp. Mirrors the orchestrator's unit-test fixture format.
const ONE_USER_LINE: &str = r#"{"type":"user","timestamp":"2026-04-18T10:30:00Z","message":{"role":"user","content":"hello"}}
"#;

const TWO_USER_LINES: &str = concat!(
    r#"{"type":"user","timestamp":"2026-04-18T10:30:00Z","message":{"role":"user","content":"hello"}}"#,
    "\n",
    r#"{"type":"user","timestamp":"2026-04-18T10:31:00Z","message":{"role":"user","content":"second"}}"#,
    "\n"
);

/// Longer than two rounds of the indexer's 10 s interval.
const INDEX_TIMEOUT: Duration = Duration::from_secs(30);

/// Stored `(line_count, source_size)` of a session, `None` without a row.
async fn stored_row(db: &Database, sid: &str) -> Option<(i64, i64)> {
    sqlx::query_as("SELECT line_count, source_size FROM session_stats WHERE session_id = ?")
        .bind(sid)
        .fetch_optional(db.pool())
        .await
        .expect("query")
}

/// Poll until the predicate returns Some, with a hard timeout. Panics
/// on timeout so a test failure makes the wait visible.
async fn await_until<T, F, Fut>(timeout: Duration, mut probe: F) -> T
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if let Some(v) = probe().await {
            return v;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("await_until timed out after {timeout:?}");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Compose a depth-2 jsonl path under `root` (mirrors Claude Code's layout).
fn session_path(root: &PathBuf, project: &str, sid: &str) -> PathBuf {
    let project_dir = root.join(project);
    std::fs::create_dir_all(&project_dir).expect("create project dir");
    project_dir.join(format!("{sid}.jsonl"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "fsnotify-dependent — flakes under nextest parallelism (run -- --ignored)"]
async fn shadow_indexer_picks_up_new_jsonl_file() {
    let db = Arc::new(
        Database::new_in_memory()
            .await
            .expect("in-memory DB for test"),
    );

    let root_dir = tempfile::tempdir().expect("tempdir");
    let root = root_dir.path().to_path_buf();

    // Pre-create the project subdirectory BEFORE starting the watcher.
    // notify on macOS (FSEvents) sometimes misses Modify events on
    // files inside subdirectories that were created after the watch
    // started — pre-creating the dir lets the kernel subscribe to its
    // inode along with the root.
    std::fs::create_dir_all(root.join("demo-project")).expect("project dir");

    let _handle = spawn_shadow_indexer_with_root(db.clone(), root.clone());

    // Generous warmup so the recursive subscription is hot before we
    // write. 500 ms is well above the FSEvents activation latency
    // observed on macOS dev machines.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let sid = "11111111-2222-3333-4444-555555555555";
    let path = session_path(&root, "demo-project", sid);
    std::fs::write(&path, ONE_USER_LINE).expect("write fixture jsonl");

    let row = await_until(INDEX_TIMEOUT, || stored_row(&db, sid)).await;
    assert_eq!(row, (1, ONE_USER_LINE.len() as i64));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "fsnotify-dependent — flakes under nextest parallelism (run -- --ignored)"]
async fn shadow_indexer_re_indexes_on_append() {
    let db = Arc::new(
        Database::new_in_memory()
            .await
            .expect("in-memory DB for test"),
    );

    let root_dir = tempfile::tempdir().expect("tempdir");
    let root = root_dir.path().to_path_buf();

    std::fs::create_dir_all(root.join("demo-project-2")).expect("project dir");
    let _handle = spawn_shadow_indexer_with_root(db.clone(), root.clone());
    tokio::time::sleep(Duration::from_millis(500)).await;

    let sid = "22222222-3333-4444-5555-666666666666";
    let path = session_path(&root, "demo-project-2", sid);
    std::fs::write(&path, ONE_USER_LINE).expect("write fixture jsonl");

    // Wait for the first index to land — line_count = 1.
    let first = (1, ONE_USER_LINE.len() as i64);
    await_until(INDEX_TIMEOUT, || async {
        stored_row(&db, sid).await.filter(|row| *row == first)
    })
    .await;

    // Brief settle so fsnotify isn't still draining the queue from
    // the first write when the second hits — under concurrent test
    // load, FSEvents can coalesce closely-spaced events into one
    // delivery, hiding the second write.
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Append a second line. The watcher should fire and the next round
    // must store the larger file.
    std::fs::write(&path, TWO_USER_LINES).expect("append second line");

    let second = (2, TWO_USER_LINES.len() as i64);
    await_until(INDEX_TIMEOUT, || async {
        stored_row(&db, sid).await.filter(|row| *row == second)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "fsnotify-dependent — flakes under nextest parallelism (run -- --ignored)"]
async fn shadow_indexer_ignores_subagent_files() {
    let db = Arc::new(
        Database::new_in_memory()
            .await
            .expect("in-memory DB for test"),
    );

    let root_dir = tempfile::tempdir().expect("tempdir");
    let root = root_dir.path().to_path_buf();

    // Pre-create the full subagent tree so the watcher's recursive
    // subscription is hot before we write — same reason as the
    // pick-up test.
    let project_dir = root.join("demo-project-3");
    let sid = "33333333-4444-5555-6666-777777777777";
    let subagent_dir = project_dir.join(sid).join("subagents");
    std::fs::create_dir_all(&subagent_dir).expect("create subagent dir");

    let _handle = spawn_shadow_indexer_with_root(db.clone(), root.clone());
    tokio::time::sleep(Duration::from_millis(500)).await;

    let subagent_path = subagent_dir.join("agent-foo.jsonl");
    std::fs::write(&subagent_path, ONE_USER_LINE).expect("write subagent jsonl");

    // Wait long enough that any indexing would have happened, then
    // assert no row was created: one round of the 10 s interval + a grace
    // window.
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert!(
        stored_row(&db, "agent-foo").await.is_none(),
        "subagent file at depth 4 must NOT be indexed by the shadow indexer"
    );
}
