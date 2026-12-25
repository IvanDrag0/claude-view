//! stage_c_outbox drainer task.
//!
//! Polls the outbox every `POLL_EMPTY_SLEEP_MS` ms and applies the pending
//! FlagDelta rows in batches; a batch and its `applied_at` marks commit
//! together. On error: backoff 1 s, retry forever.
//!
//! The indexer and the startup rebuild drain first in their own transaction
//! ([`drain_all_tx`]), so for them `session_flags` and the rollups agree on
//! which sessions are archived.

use std::sync::Arc;
use std::time::Duration;

use sqlx::SqliteConnection;

use super::consumer::StageCError;
use super::flag_delta::{apply_flag_delta_tx, FlagDelta};
use super::outbox::{mark_applied, select_pending};
use crate::Database;

const POLL_EMPTY_SLEEP_MS: u64 = 200;
const POLL_ERROR_SLEEP_MS: u64 = 1_000;
const BATCH_SIZE: i64 = 100;

#[derive(Debug, Clone, Default)]
pub struct DrainBatchSummary {
    pub rows_observed: u64,
    pub rows_applied: u64,
    pub rows_failed: u64,
}

/// Drain one batch of pending FlagDeltas in one transaction.
pub async fn run_drain_batch(db: Arc<Database>) -> Result<DrainBatchSummary, StageCError> {
    // Read first: an idle poll must not take the write lock.
    if select_pending(db.pool(), 1).await?.is_empty() {
        return Ok(DrainBatchSummary::default());
    }
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    let summary = drain_batch_tx(&mut tx).await?;
    tx.commit().await?;
    Ok(summary)
}

/// Apply every pending FlagDelta inside the caller's write transaction.
pub(crate) async fn drain_all_tx(conn: &mut SqliteConnection) -> Result<(), StageCError> {
    while drain_batch_tx(conn).await?.rows_applied > 0 {}
    Ok(())
}

async fn drain_batch_tx(conn: &mut SqliteConnection) -> Result<DrainBatchSummary, StageCError> {
    let pending = select_pending(&mut *conn, BATCH_SIZE).await?;
    let mut summary = DrainBatchSummary {
        rows_observed: pending.len() as u64,
        ..Default::default()
    };
    let mut applied_seqs = Vec::with_capacity(pending.len());
    for row in &pending {
        let delta: FlagDelta = match serde_json::from_str(&row.payload) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!(
                    seq = row.seq,
                    error = %e,
                    "stage_c_outbox row has unparseable payload — skipping"
                );
                summary.rows_failed += 1;
                continue;
            }
        };
        apply_flag_delta_tx(conn, &delta).await?;
        applied_seqs.push(row.seq);
        summary.rows_applied += 1;
    }

    let now_ms = jiff::Timestamp::now().as_millisecond();
    mark_applied(conn, &applied_seqs, now_ms).await?;
    Ok(summary)
}

pub async fn run_forever(db: Arc<Database>) {
    loop {
        match run_drain_batch(db.clone()).await {
            Ok(s) if s.rows_observed == 0 => {
                tokio::time::sleep(Duration::from_millis(POLL_EMPTY_SLEEP_MS)).await;
            }
            Ok(s) => {
                tracing::debug!(
                    observed = s.rows_observed,
                    applied = s.rows_applied,
                    failed = s.rows_failed,
                    "stage_c_outbox drain batch complete"
                );
            }
            Err(e) => {
                tracing::warn!(error = %e, "drainer batch failed — backing off");
                tokio::time::sleep(Duration::from_millis(POLL_ERROR_SLEEP_MS)).await;
            }
        }
    }
}

/// Spawn the drainer on the current tokio runtime.
pub fn spawn_outbox_drainer(db: Arc<Database>) {
    tokio::spawn(run_forever(db));
}
