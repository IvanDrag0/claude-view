//! JSONL file collection utility for search.
//!
//! Scans `~/.claude/projects/`, and the archive folder on request, for session
//! JSONL files.
//! Used by `search_service::execute_search()` for session search.

use std::collections::HashSet;

use claude_view_core::discovery::{claude_projects_dirs, resolve_project_path_with_cwd};
use claude_view_search::JsonlFile;

use crate::error::ApiError;

/// Scan ~/.claude/projects/ for all JSONL session files.
/// Optionally keep only the given session IDs.
/// With `include_archive`, scan the archive folder too.
///
/// Used by `search_service::execute_search()`.
pub fn collect_jsonl_files(
    session_ids: Option<&HashSet<String>>,
    include_archive: bool,
) -> Result<Vec<JsonlFile>, ApiError> {
    let mut projects_dirs =
        claude_projects_dirs().map_err(|e| ApiError::Internal(format!("Projects dir: {e}")))?;

    if include_archive {
        projects_dirs.push(claude_view_core::paths::archive_dir());
    }

    let mut files: Vec<JsonlFile> = Vec::new();

    for projects_dir in &projects_dirs {
        if let Ok(entries) = std::fs::read_dir(projects_dir) {
            for entry in entries.flatten() {
                let project_dir = entry.path();
                if !project_dir.is_dir() {
                    continue;
                }

                let dir_name = entry.file_name().to_string_lossy().to_string();
                let resolved = resolve_project_path_with_cwd(&dir_name, None);

                if let Ok(sessions) = std::fs::read_dir(&project_dir) {
                    for session in sessions.flatten() {
                        let path = session.path();
                        if path.extension().is_some_and(|e| e == "jsonl") {
                            let session_id = path
                                .file_stem()
                                .map(|s| s.to_string_lossy().to_string())
                                .unwrap_or_default();
                            // If session_ids filter provided, skip files not in the set
                            if let Some(ids) = session_ids
                                && !ids.contains(&session_id)
                            {
                                continue;
                            }
                            let modified_at = path
                                .metadata()
                                .and_then(|m| m.modified())
                                .map(|t| {
                                    t.duration_since(std::time::UNIX_EPOCH)
                                        .unwrap_or_default()
                                        .as_secs() as i64
                                })
                                .unwrap_or(0);

                            files.push(JsonlFile {
                                path,
                                session_id,
                                project: resolved.display_name.clone(),
                                project_path: resolved.full_path.clone(),
                                modified_at,
                            });
                        }
                    }
                }
            }
        }
    }

    Ok(files)
}
