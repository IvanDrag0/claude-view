//! Archive and unarchive handlers (single + bulk).

use std::io;
use std::path::{Component, Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::Json;

use crate::error::{ApiError, ApiResult};
use crate::live::process::is_pid_alive;
use crate::state::AppState;

use super::types::{ArchiveResponse, BulkArchiveRequest, BulkArchiveResponse};

/// Returns archive dir — respects `CLAUDE_VIEW_DATA_DIR` for sandbox envs.
fn archive_base_dir() -> PathBuf {
    claude_view_core::paths::archive_dir()
}

/// The `projects/` root an unarchived session should be restored into.
///
/// Uses the `config_dir` recorded when the session was indexed, falling back
/// to the primary root for sessions indexed before that column existed or
/// whose path never matched Claude Code's layout.
async fn restore_projects_root(state: &Arc<AppState>, session_id: &str) -> ApiResult<PathBuf> {
    let config_dir = state
        .db
        .get_session_config_dir(session_id)
        .await
        .map_err(|e| ApiError::Internal(format!("DB error: {e}")))?
        .unwrap_or_default();

    if !config_dir.is_empty() {
        return Ok(PathBuf::from(config_dir).join("projects"));
    }

    claude_view_core::discovery::claude_projects_dir()
        .map_err(|e| ApiError::Internal(format!("Cannot determine projects dir: {e}")))
}

/// Whether the Claude Code process of a session is still running.
async fn is_running(state: &AppState, session_id: &str) -> bool {
    // A tmux session is keyed by its tmux name, not by its session id.
    let key = state
        .claude_session_id_index
        .read()
        .await
        .get(session_id)
        .cloned()
        .unwrap_or_else(|| session_id.to_string());
    let sessions = state.live_sessions.read().await;
    sessions
        .get(&key)
        .and_then(|session| session.hook.pid)
        .is_some_and(is_pid_alive)
}

/// Move a session file, refusing to replace an existing one.
async fn move_file(src: &FsPath, dest: &FsPath) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    if tokio::fs::try_exists(dest).await? {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    tokio::fs::rename(src, dest).await
}

/// Move the file of a session flagged as archived into the archive folder.
///
/// A failed move is not an error: the flag alone keeps the session archived,
/// and its stored path stays true.
async fn move_to_archive(state: &AppState, id: &str, file_path: &str) {
    let src = PathBuf::from(file_path);
    let (Some(project), Some(name)) = (src.parent().and_then(|p| p.file_name()), src.file_name())
    else {
        return;
    };
    let dest = archive_base_dir().join(project).join(name);
    if let Err(e) = move_file(&src, &dest).await {
        tracing::warn!(session_id = %id, error = %e, "failed to move session file to archive");
        return;
    }
    if let Err(e) = state
        .db
        .update_session_file_path(id, &dest.to_string_lossy())
        .await
    {
        tracing::error!(session_id = %id, error = %e, "failed to update session file path in DB after move");
    }
    state.session_catalog.record_move(id, dest, true);
}

/// Move a session file out of the archive folder and return its path.
///
/// Returns the stored path when the file never moved into the archive.
async fn restore_file(state: &Arc<AppState>, id: &str) -> ApiResult<String> {
    let current = match state.session_catalog.get_archived(id) {
        Some(row) => row.file_path,
        None => state
            .db
            .get_session_file_path(id)
            .await
            .map_err(|e| ApiError::Internal(format!("DB error: {e}")))?
            .ok_or_else(|| ApiError::NotFound(format!("Session {id} not found")))?
            .into(),
    };
    let archive_base = archive_base_dir();
    let Ok(relative) = current.strip_prefix(&archive_base) else {
        return Ok(current.to_string_lossy().into_owned());
    };

    // Security: validate no path traversal in relative components
    if !relative
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
    {
        return Err(ApiError::BadRequest("Invalid archive path".to_string()));
    }

    // Restore into the config dir the session came from. Archiving
    // flattens `{config_dir}/projects/{project}/` to
    // `{archive}/{project}/`, so without this a session archived from a
    // non-primary config dir would reappear under ~/.claude.
    let original = restore_projects_root(state, id).await?.join(relative);
    let original_path = original.to_string_lossy().into_owned();
    if current.exists() {
        move_file(&current, &original)
            .await
            .map_err(|e| match e.kind() {
                io::ErrorKind::AlreadyExists => ApiError::Conflict(
                    "A newer copy of this session exists, so the archived one was not restored."
                        .to_string(),
                ),
                _ => ApiError::Internal(format!("Failed to move file back from archive: {e}")),
            })?;
        // `unarchive_session` skips a session that has no archive flag.
        state
            .db
            .update_session_file_path(id, &original_path)
            .await
            .map_err(|e| ApiError::Internal(format!("DB error: {e}")))?;
        state.session_catalog.record_move(id, original, false);
    }
    Ok(original_path)
}

#[utoipa::path(post, path = "/api/sessions/{id}/archive", tag = "sessions",
    params(("id" = String, Path, description = "Session ID")),
    responses(
        (status = 200, description = "Session archived successfully", body = ArchiveResponse),
        (status = 404, description = "Session not found"),
        (status = 409, description = "Session is still running"),
    )
)]
pub async fn archive_session_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<ArchiveResponse>> {
    if is_running(&state, &id).await {
        return Err(ApiError::Conflict(
            "This session is still running. Close it before archiving.".to_string(),
        ));
    }

    let file_path = state
        .db
        .archive_session(&id)
        .await
        .map_err(|e| {
            tracing::error!("Failed to archive session {id}: {e}");
            ApiError::Internal(format!("archive failed: {e}"))
        })?
        .ok_or(ApiError::NotFound(format!(
            "Session {id} not found or already archived"
        )))?;

    move_to_archive(&state, &id, &file_path).await;

    Ok(Json(ArchiveResponse { archived: true }))
}

#[utoipa::path(post, path = "/api/sessions/{id}/unarchive", tag = "sessions",
    params(("id" = String, Path, description = "Session ID")),
    responses(
        (status = 200, description = "Session unarchived successfully", body = ArchiveResponse),
        (status = 404, description = "Session not found"),
        (status = 409, description = "A newer copy of the session exists"),
    )
)]
pub async fn unarchive_session_handler(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<ArchiveResponse>> {
    let new_path = restore_file(&state, &id).await?;

    state
        .db
        .unarchive_session(&id, &new_path)
        .await
        .map_err(|e| ApiError::Internal(format!("unarchive failed: {e}")))?;

    Ok(Json(ArchiveResponse { archived: false }))
}

#[utoipa::path(post, path = "/api/sessions/archive", tag = "sessions",
    request_body = BulkArchiveRequest,
    responses(
        (status = 200, description = "Sessions archived in bulk; running ones are skipped", body = BulkArchiveResponse),
    )
)]
pub async fn bulk_archive_handler(
    State(state): State<Arc<AppState>>,
    Json(body): Json<BulkArchiveRequest>,
) -> ApiResult<Json<BulkArchiveResponse>> {
    let mut ids = Vec::new();
    for id in body.ids {
        if !is_running(&state, &id).await {
            ids.push(id);
        }
    }

    let results = state
        .db
        .archive_sessions_bulk(&ids)
        .await
        .map_err(|e| ApiError::Internal(format!("bulk archive failed: {e}")))?;

    for (id, file_path) in &results {
        move_to_archive(&state, id, file_path).await;
    }

    Ok(Json(BulkArchiveResponse {
        archived_count: results.len(),
    }))
}

#[utoipa::path(post, path = "/api/sessions/unarchive", tag = "sessions",
    request_body = BulkArchiveRequest,
    responses(
        (status = 200, description = "Sessions unarchived in bulk", body = BulkArchiveResponse),
    )
)]
pub async fn bulk_unarchive_handler(
    State(state): State<Arc<AppState>>,
    Json(body): Json<BulkArchiveRequest>,
) -> ApiResult<Json<BulkArchiveResponse>> {
    let mut file_paths: Vec<(String, String)> = Vec::new();
    for id in body.ids {
        match restore_file(&state, &id).await {
            Ok(path) => file_paths.push((id, path)),
            Err(e) => tracing::warn!(session_id = %id, error = %e, "bulk unarchive: skipped"),
        }
    }

    let count = state
        .db
        .unarchive_sessions_bulk(&file_paths)
        .await
        .map_err(|e| ApiError::Internal(format!("bulk unarchive failed: {e}")))?;

    Ok(Json(BulkArchiveResponse {
        archived_count: count,
    }))
}
