//! Watches the Claude Code projects folders and asks `indexer_parallel` to read
//! a changed session again.
//!
//! The watcher is separate from the live manager's: two `notify` watchers on
//! one root cost little, and neither module depends on the other.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use super::watcher::{start_watcher, FileEvent, FILE_EVENT_CHANNEL_CAPACITY};
use crate::indexer_parallel::{
    build_index_hints_multi, reindex_session_file, scan_and_index_all_dirs,
};
use crate::Database;

/// Time between two rounds of reading changed sessions again. A transcript can
/// reach hundreds of megabytes, so reads are spaced and never overlap.
const REINDEX_INTERVAL: Duration = Duration::from_secs(10);

/// Default fsnotify roots.
///
/// `~/.claude/projects/` plus any additional config dirs the user has
/// opted into (see `claude_view_core::discovery::claude_projects_dirs`).
/// Empty if `HOME` is unset (CI, broken environments) so callers can
/// no-op instead of crashing.
pub fn default_projects_dirs() -> Vec<PathBuf> {
    claude_view_core::discovery::claude_projects_dirs_or_empty()
}

/// Primary fsnotify root: `~/.claude/projects/`. Returned as `None` if
/// `HOME` is unset.
///
/// Prefer [`default_projects_dirs`] for anything that walks or watches
/// sessions; this remains for callers that specifically mean the primary
/// directory.
pub fn default_projects_dir() -> Option<PathBuf> {
    default_projects_dirs().into_iter().next()
}

/// Spawn the indexer_v2 shadow-indexer task and return its handle.
///
/// Runs forever (until the watcher channel closes — i.e. process
/// shutdown). The returned [`JoinHandle`] is informational; dropping it
/// does not stop the task. `notify::Watcher` is moved into the task and
/// kept alive there for the duration of monitoring.
///
/// Uses `default_projects_dirs()` for the watch roots. If `HOME` is
/// unavailable, logs a warning and returns a handle to an immediately-
/// completed task (no watcher started, no indexer running).
///
/// For test injection or non-default roots, see
/// [`spawn_shadow_indexer_with_root`] and
/// [`spawn_shadow_indexer_with_roots`].
pub fn spawn_shadow_indexer(db: Arc<Database>) -> JoinHandle<()> {
    let roots = default_projects_dirs();
    if roots.is_empty() {
        tracing::warn!(
            "indexer_v2: HOME not set — shadow indexer disabled. \
             session_stats will not auto-update."
        );
        return tokio::spawn(async {});
    }
    spawn_shadow_indexer_with_roots(db, roots)
}

/// Same as [`spawn_shadow_indexer`] but takes a single explicit watch
/// root. Used by integration tests that want to point the indexer at a
/// tempdir instead of the user's `~/.claude/projects/`.
pub fn spawn_shadow_indexer_with_root(db: Arc<Database>, projects_dir: PathBuf) -> JoinHandle<()> {
    spawn_shadow_indexer_with_roots(db, vec![projects_dir])
}

/// Same as [`spawn_shadow_indexer`] but takes an explicit set of watch
/// roots. One watcher and one worker serve all of them.
pub fn spawn_shadow_indexer_with_roots(
    db: Arc<Database>,
    projects_dirs: Vec<PathBuf>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let (tx, mut rx) = mpsc::channel::<FileEvent>(FILE_EVENT_CHANNEL_CAPACITY);
        let (_watcher_handle, dropped) = match start_watcher(projects_dirs.clone(), tx) {
            Ok(pair) => pair,
            Err(e) => {
                tracing::error!(error = %e, "indexer_v2: start_watcher failed; shadow indexer exiting");
                return;
            }
        };

        let mut last_dropped = 0u64;
        let mut dirty: HashMap<String, PathBuf> = HashMap::new();
        let mut tick = tokio::time::interval(REINDEX_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);

        tracing::info!(
            projects_dirs = %display_roots(&projects_dirs),
            root_count = projects_dirs.len(),
            "indexer_v2 shadow indexer running"
        );

        loop {
            tokio::select! {
                event = rx.recv() => {
                    let cur_dropped = dropped.load(Ordering::Relaxed);
                    if cur_dropped > last_dropped {
                        last_dropped = cur_dropped;
                        tracing::warn!(
                            dropped_total = cur_dropped,
                            "indexer_v2: cumulative dropped events"
                        );
                    }
                    match event {
                        None => break,
                        Some(FileEvent::Modified(path)) => {
                            if !claude_view_core::discovery::is_preferred_session_path(
                                &path,
                                &projects_dirs,
                            ) {
                                continue;
                            }
                            if let Some(id) = path.file_stem().and_then(|s| s.to_str()) {
                                dirty.insert(id.to_string(), path);
                            }
                        }
                        Some(FileEvent::Removed(_)) => {}
                        Some(FileEvent::Rescan) => rescan(&db, &projects_dirs).await,
                    }
                }
                _ = tick.tick() => {
                    for (_, path) in std::mem::take(&mut dirty) {
                        if let Err(error) = reindex_session_file(&db, &path).await {
                            tracing::warn!(
                                error,
                                path = %path.display(),
                                "live re-read failed; the next scan retries"
                            );
                        }
                    }
                }
            }
        }

        tracing::info!("indexer_v2: watcher channel closed; shadow indexer exiting");
    })
}

/// The watcher lost events: scan every session under the config dirs of `projects_dirs`.
async fn rescan(db: &Database, projects_dirs: &[PathBuf]) {
    let claude_dirs: Vec<PathBuf> = projects_dirs
        .iter()
        .filter_map(|dir| dir.parent().map(Path::to_path_buf))
        .collect();
    let hints = build_index_hints_multi(&claude_dirs);
    match scan_and_index_all_dirs(&claude_dirs, db, &hints, None, |_| {}, |_| {}, || {}).await {
        Ok((indexed, skipped)) => {
            tracing::warn!(
                indexed,
                skipped,
                "indexer_v2: scan after lost events finished"
            )
        }
        Err(error) => tracing::warn!(error, "indexer_v2: scan after lost events failed"),
    }
}

/// Render a root list for a single tracing field.
fn display_roots(roots: &[PathBuf]) -> String {
    roots
        .iter()
        .map(|r| r.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}
