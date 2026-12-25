// crates/db/src/indexer_parallel/orchestrator/phase_write.rs
// Phase 2: sequential chunked SQLite writes (single writer, no parallelism).

use std::collections::HashMap;
use std::sync::Arc;

use crate::stage_c::drainer::drain_all_tx;
use crate::stage_c::{apply_contribution, read_contribution, StageCError};
use crate::Database;

use super::super::cost::per_model_tokens;
use super::super::types::ScannedSession;
use super::super::usage::replace_usage;

/// Write parsed sessions to SQLite in chunked transactions of 200.
///
/// Writes session upserts, breakdowns, usage rows, topology, hook events, and the rollup
/// rows each session counts in.
/// Fires `on_file_done` after each chunk is committed.
/// Returns the number of sessions written.
#[tracing::instrument(skip_all)]
pub(crate) async fn run_phase_write<F>(
    db: &Database,
    indexed_sessions: &[ScannedSession],
    seen_at: i64,
    on_file_done: &Arc<F>,
) -> Result<usize, String>
where
    F: Fn(&str) + Send + Sync + 'static,
{
    let mut indexed_count: usize = 0;

    for chunk in indexed_sessions.chunks(200) {
        let mut tx = db
            .pool()
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(|e| format!("Failed to begin write transaction: {}", e))?;

        sqlx::query("PRAGMA busy_timeout = 30000")
            .execute(&mut *tx)
            .await
            .map_err(|e| format!("Failed to set busy_timeout: {}", e))?;

        drain_all_tx(&mut tx)
            .await
            .map_err(|e| format!("Failed to apply pending flag changes: {}", e))?;

        // Dedup and UPSERT models FIRST -- turns.model_id has FK to models.id
        let mut chunk_models: HashMap<String, ()> = HashMap::new();
        for scanned in chunk {
            for model in &scanned.session.models_seen {
                chunk_models.entry(model.clone()).or_insert(());
            }
        }
        if !chunk_models.is_empty() {
            let model_ids: Vec<String> = chunk_models.into_keys().collect();
            crate::queries::batch_upsert_models_tx(&mut tx, &model_ids, seen_at)
                .await
                .map_err(|e| format!("Failed to upsert models: {}", e))?;
        }

        for scanned in chunk {
            write_single_session(&mut tx, scanned).await?;
        }

        tx.commit()
            .await
            .map_err(|e| format!("Failed to commit write transaction: {}", e))?;

        for scanned in chunk {
            on_file_done(&scanned.session.parsed.id);
        }

        indexed_count += chunk.len();

        tokio::task::yield_now().await;
    }

    Ok(indexed_count)
}

/// Write a single session's data within an existing transaction.
async fn write_single_session(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    scanned: &ScannedSession,
) -> Result<(), String> {
    let session = &scanned.session;
    let rollup_error =
        |e: StageCError| format!("Failed to update rollups for {}: {}", session.parsed.id, e);

    // Archived after the scan read its state: like every archived session, it is not
    // read again, and the rollups do not count it.
    let archived: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM session_flags \
         WHERE session_id = ?1 AND archived_at IS NOT NULL)",
    )
    .bind(&session.parsed.id)
    .fetch_one(&mut **tx)
    .await
    .map_err(|e| format!("Failed to read flags of {}: {}", session.parsed.id, e))?;
    if archived {
        return Ok(());
    }

    let before = read_contribution(tx, &session.parsed.id)
        .await
        .map_err(rollup_error)?;

    crate::queries::sessions::execute_upsert_session_stats_from_parsed(&mut **tx, &session.parsed)
        .await
        .map_err(|e| {
            format!(
                "Failed to upsert session_stats row {}: {}",
                session.parsed.id, e
            )
        })?;

    let per_model = per_model_tokens(&session.turns);
    let cache_5m: u64 = per_model.values().map(|u| u.cache_creation_5m_tokens).sum();
    let cache_1hr: u64 = per_model
        .values()
        .map(|u| u.cache_creation_1hr_tokens)
        .sum();
    let to_json_error = |e: serde_json::Error| {
        format!(
            "Failed to serialize breakdowns of {}: {}",
            session.parsed.id, e
        )
    };
    sqlx::query(
        "UPDATE session_stats SET \
         per_model_tokens_json = ?2, invocation_counts = ?3, line_count = ?4, \
         cache_creation_5m_tokens = ?5, cache_creation_1hr_tokens = ?6 \
         WHERE session_id = ?1",
    )
    .bind(&session.parsed.id)
    .bind(serde_json::to_string(&per_model).map_err(to_json_error)?)
    .bind(serde_json::to_string(&scanned.invocation_counts).map_err(to_json_error)?)
    .bind(scanned.line_count)
    .bind(cache_5m as i64)
    .bind(cache_1hr as i64)
    .execute(&mut **tx)
    .await
    .map_err(|e| {
        format!(
            "Failed to update breakdowns of session_stats {}: {}",
            session.parsed.id, e
        )
    })?;

    replace_usage(tx, &session.parsed.id, &scanned.usage)
        .await
        .map_err(|e| format!("Failed to store usage for {}: {}", session.parsed.id, e))?;

    if session.cwd.is_some() {
        sqlx::query(
            "UPDATE session_stats SET \
             session_cwd = COALESCE(?1, session_cwd), \
             git_root = COALESCE(?2, git_root) \
             WHERE session_id = ?3",
        )
        .bind(session.cwd.as_deref())
        .bind(session.git_root.as_deref())
        .bind(&session.parsed.id)
        .execute(&mut **tx)
        .await
        .map_err(|e| {
            format!(
                "Failed to update topology session_stats {}: {}",
                session.parsed.id, e
            )
        })?;
    }

    if !session.hook_progress_events.is_empty() {
        let mut events = session.hook_progress_events.clone();
        events.sort_by(|a, b| {
            a.timestamp
                .cmp(&b.timestamp)
                .then(a.event_name.cmp(&b.event_name))
                .then(a.tool_name.cmp(&b.tool_name))
                .then(a.source.cmp(&b.source))
        });
        events.dedup_by(|a, b| {
            a.timestamp == b.timestamp
                && a.event_name == b.event_name
                && a.tool_name == b.tool_name
                && a.source == b.source
        });

        crate::queries::hook_events::insert_hook_events_tx(tx, &session.parsed.id, &events)
            .await
            .map_err(|e| {
                format!(
                    "Failed to insert hook events for {}: {}",
                    session.parsed.id, e
                )
            })?;
    }

    let after = read_contribution(tx, &session.parsed.id)
        .await
        .map_err(rollup_error)?;
    if before != after {
        for (contribution, sign) in [(before, -1), (after, 1)] {
            if let Some(contribution) = contribution {
                apply_contribution(tx, &contribution, sign)
                    .await
                    .map_err(rollup_error)?;
            }
        }
    }

    Ok(())
}
