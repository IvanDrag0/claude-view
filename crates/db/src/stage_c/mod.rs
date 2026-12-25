//! Stage C: the daily, weekly and monthly rollup tables.
//!
//! | Sub-module   | Purpose                                                       |
//! |--------------|---------------------------------------------------------------|
//! | `consumer`   | One session's contribution: read it, add it, take it away     |
//! | `rebuild`    | Empty the tables and add every session again, at startup      |
//! | `flag_delta` | Archive, unarchive and category changes                       |
//! | `outbox`     | Durable queue of flag changes, filled by the flag fold        |
//! | `drainer`    | Applies the queue                                             |
//! | `fold`       | Adds line and commit counts from `contribution_snapshots`     |
//!
//! `indexer_parallel` applies the difference a changed session makes in the
//! same transaction as its `session_stats` row, so after every commit of the
//! indexer the rollups equal a rebuild.

pub mod consumer;
pub mod drainer;
pub mod flag_delta;
pub mod fold;
pub(crate) mod outbox;
pub mod rebuild;

pub use consumer::{apply_contribution, read_contribution, SessionContribution, StageCError};
pub use drainer::{run_drain_batch, spawn_outbox_drainer, DrainBatchSummary};
pub use flag_delta::FlagDelta;
pub use fold::{fold_contribution_snapshots_into_rollups, FoldSummary};
pub use rebuild::{full_rebuild_from_session_stats, RebuildSummary};

/// Composed rebuild entry point — empties the rollup tables, replays
/// `session_stats`, then folds `contribution_snapshots`
/// for the Phase-5-blocked line / commit fields.
///
/// This is the entry point `app_factory.rs` should call at startup.
/// The two sub-steps remain public for tests that need to assert on
/// intermediate state (e.g. Stage-C-only baseline before fold).
///
/// ## Atomicity
///
/// Not atomic across the two phases: each commits on its own, so a failing
/// fold leaves the line and commit fields empty until the next rebuild.
pub async fn full_rebuild_with_snapshots(
    pool: &sqlx::SqlitePool,
) -> Result<(RebuildSummary, FoldSummary), StageCError> {
    let rebuild = full_rebuild_from_session_stats(pool).await?;
    let fold = fold_contribution_snapshots_into_rollups(pool).await?;
    Ok((rebuild, fold))
}
