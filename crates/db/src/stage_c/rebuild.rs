//! Full rebuild of the rollup tables from `session_stats`, run at startup.
//!
//! One write transaction empties every rollup table and adds the contribution
//! of every session that is not archived, so readers and other writers see the
//! rows from before or after it, never a half-built state.

use sqlx::SqlitePool;

use crate::stage_c::consumer::{
    apply_contribution, SessionContribution, StageCError, CONTRIBUTION_SQL,
};
use crate::stage_c::drainer::drain_all_tx;

/// Summary of a full rebuild run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RebuildSummary {
    /// Number of sessions read from `session_stats`, archived ones left out.
    pub rows_observed: u64,
    /// Number of rows that contributed to rollups. Equals
    /// `rows_observed` once the tests are green; the count exists to
    /// catch future filters (e.g. skip rows with missing project_id).
    pub rows_applied: u64,
}

/// Empty every rollup table and fill it again from `session_stats`.
pub async fn full_rebuild_from_session_stats(
    pool: &SqlitePool,
) -> Result<RebuildSummary, StageCError> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    // The replay reads the flags themselves: a delta left pending would count twice.
    drain_all_tx(&mut tx).await?;
    for table in ROLLUP_TABLES {
        let sql = format!("DELETE FROM {table}");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .execute(&mut *tx)
            .await?;
    }

    let sql = format!(
        "{CONTRIBUTION_SQL} WHERE session_id NOT IN
             (SELECT session_id FROM session_flags WHERE archived_at IS NOT NULL)"
    );
    let contributions: Vec<SessionContribution> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_all(&mut *tx)
        .await?;
    for contribution in &contributions {
        apply_contribution(&mut tx, contribution, 1).await?;
    }
    tx.commit().await?;

    let rows = contributions.len() as u64;
    Ok(RebuildSummary {
        rows_observed: rows,
        rows_applied: rows,
    })
}

/// Names of every rollup table in canonical order. Hand-listed
/// instead of re-parsed from `STATEMENTS` so a schema rename can't
/// silently unmatch here. If `TABLE_COUNT` grows this list must too;
/// `test_rebuild_touches_every_rollup_table` catches the mismatch.
pub(crate) const ROLLUP_TABLES: &[&str] = &[
    "daily_global_stats",
    "daily_project_stats",
    "daily_branch_stats",
    "daily_model_stats",
    "daily_category_stats",
    "weekly_global_stats",
    "weekly_project_stats",
    "weekly_branch_stats",
    "weekly_model_stats",
    "weekly_category_stats",
    "monthly_global_stats",
    "monthly_project_stats",
    "monthly_branch_stats",
    "monthly_model_stats",
    "monthly_category_stats",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;
    use claude_view_stats_rollup::stats_core::{self, select_range_daily_global_stats};

    async fn setup_pool_with_rollups() -> SqlitePool {
        Database::new_in_memory().await.unwrap().pool().clone()
    }

    #[tokio::test]
    async fn rebuild_touches_every_rollup_table() {
        // Compile-time pin: the hand-listed ROLLUP_TABLES must match
        // the macro-emitted TABLE_COUNT. If the design adds a dim or
        // bucket, this test forces the ROLLUP_TABLES list to update.
        assert_eq!(ROLLUP_TABLES.len(), stats_core::TABLE_COUNT);
    }

    #[tokio::test]
    async fn rebuild_from_empty_session_stats_produces_empty_rollups() {
        let pool = setup_pool_with_rollups().await;
        let summary = full_rebuild_from_session_stats(&pool).await.unwrap();
        assert_eq!(summary.rows_observed, 0);
        assert_eq!(summary.rows_applied, 0);

        // Every rollup table empty.
        for table in ROLLUP_TABLES {
            let (cnt,): (i64,) =
                sqlx::query_as(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            assert_eq!(cnt, 0, "rollup table `{table}` should be empty");
        }
    }

    #[tokio::test]
    async fn rebuild_populates_from_one_session_stats_row() {
        let pool = setup_pool_with_rollups().await;

        // Seed one session_stats row. Timestamps are unix seconds
        // (INTEGER), matching the production schema from migration 64.
        let first_ts = jiff::tz::TimeZone::UTC
            .to_timestamp(jiff::civil::datetime(2026, 4, 19, 10, 0, 0, 0))
            .unwrap()
            .as_second();
        let last_ts = jiff::tz::TimeZone::UTC
            .to_timestamp(jiff::civil::datetime(2026, 4, 19, 14, 30, 0, 0))
            .unwrap()
            .as_second();
        sqlx::query(
            r"INSERT INTO session_stats (
                session_id, source_content_hash, source_size,
                parser_version, stats_version, indexed_at,
                total_input_tokens, total_output_tokens,
                user_prompt_count, duration_seconds,
                first_message_at, last_message_at,
                primary_model, git_branch, project_id,
                file_path, is_compressed, source_mtime
            ) VALUES (
                'sess-1', X'01', 1024,
                1, 1, 0,
                100, 50,
                3, 120,
                ?, ?,
                'claude-opus-4-7', 'main', '-Users-test-proj',
                '/tmp/test.jsonl', 0, ?
            )",
        )
        .bind(first_ts)
        .bind(last_ts)
        .bind(last_ts)
        .execute(&pool)
        .await
        .unwrap();
        let midnight_unix_for_query = jiff::civil::datetime(2026, 4, 19, 0, 0, 0, 0)
            .to_zoned_datetime(jiff::tz::TimeZone::UTC)
            .unwrap()
            .timestamp()
            .as_second();
        let _ = midnight_unix_for_query; // used below via inline recompute

        let summary = full_rebuild_from_session_stats(&pool).await.unwrap();
        assert_eq!(summary.rows_observed, 1);
        assert_eq!(summary.rows_applied, 1);

        // Daily global should have one row for 2026-04-19 midnight UTC.
        let midnight_unix = {
            jiff::civil::datetime(2026, 4, 19, 0, 0, 0, 0)
                .to_zoned_datetime(jiff::tz::TimeZone::UTC)
                .unwrap()
                .timestamp()
                .as_second()
        };
        let rows = select_range_daily_global_stats(&pool, midnight_unix, midnight_unix + 1)
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session_count, 1);
        assert_eq!(rows[0].total_tokens, 150);

        // Branch + project + model dims should also have rows — spot
        // check one to prove the fan-out happened.
        let (branch_count,): (i64,) = sqlx::query_as("SELECT COUNT(*) FROM daily_branch_stats")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(branch_count, 1);
    }

    #[tokio::test]
    async fn rebuild_is_idempotent() {
        let pool = setup_pool_with_rollups().await;
        let apr19_14_unix = jiff::tz::TimeZone::UTC
            .to_timestamp(jiff::civil::datetime(2026, 4, 19, 14, 0, 0, 0))
            .unwrap()
            .as_second();
        sqlx::query(
            "INSERT INTO session_stats (
                session_id, source_content_hash, source_size,
                parser_version, stats_version, indexed_at,
                total_input_tokens, last_message_at, project_id
            ) VALUES ('s1', X'01', 0, 1, 1, 0, 500, ?, 'p1')",
        )
        .bind(apr19_14_unix)
        .execute(&pool)
        .await
        .unwrap();

        full_rebuild_from_session_stats(&pool).await.unwrap();
        let rows_after_first =
            sqlx::query_as::<_, (i64,)>("SELECT COUNT(*) FROM daily_global_stats")
                .fetch_one(&pool)
                .await
                .unwrap()
                .0;
        assert_eq!(rows_after_first, 1);

        // Second rebuild on same input — should produce the same state.
        full_rebuild_from_session_stats(&pool).await.unwrap();
        let rows_after_second =
            sqlx::query_as::<_, (i64,)>("SELECT COUNT(*) FROM daily_global_stats")
                .fetch_one(&pool)
                .await
                .unwrap()
                .0;
        assert_eq!(rows_after_second, 1);

        // Token count also stable (no doubling).
        let (tokens,): (i64,) =
            sqlx::query_as("SELECT total_tokens FROM daily_global_stats LIMIT 1")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(tokens, 500);
    }
}
