//! What one session adds to the rollup tables, and the one statement that adds
//! it or takes it away.
//!
//! A rollup row is a sum over sessions. Every writer of `session_stats` reads
//! the session's contribution before and after its write, in the same
//! transaction, and applies the difference; the startup rebuild applies the
//! same contribution for every row. Branch and model rows exist only for
//! sessions that have a branch or a model.

use claude_view_stats_rollup::Bucket;
use sqlx::sqlite::SqliteRow;
use sqlx::{FromRow, Row, SqliteConnection};
use thiserror::Error;

/// Errors raised while reading or writing the rollup tables.
#[derive(Debug, Error)]
pub enum StageCError {
    #[error("sqlx error while updating the rollup tables: {0}")]
    Sqlx(#[from] sqlx::Error),
}

/// One session's share of the rollup rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionContribution {
    /// Empty when unknown.
    pub project_id: String,
    pub git_branch: Option<String>,
    pub primary_model: Option<String>,
    /// Unix seconds; decides the day, week and month.
    pub observed_at: i64,
    pub total_tokens: i64,
    pub prompt_count: i64,
    pub duration_ms: i64,
}

impl FromRow<'_, SqliteRow> for SessionContribution {
    fn from_row(row: &SqliteRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            project_id: row.try_get("project_id")?,
            git_branch: row.try_get("git_branch")?,
            primary_model: row.try_get("primary_model")?,
            observed_at: row.try_get("observed_at")?,
            total_tokens: row.try_get("total_tokens")?,
            prompt_count: row.try_get("prompt_count")?,
            duration_ms: row.try_get("duration_ms")?,
        })
    }
}

/// Selects a [`SessionContribution`] per stored session; callers append a `WHERE`.
pub(super) const CONTRIBUTION_SQL: &str = "
    SELECT COALESCE(project_id, '') AS project_id, git_branch, primary_model,
           COALESCE(NULLIF(last_message_at, 0), NULLIF(first_message_at, 0), source_mtime, 0)
               AS observed_at,
           total_input_tokens + total_output_tokens + cache_read_tokens + cache_creation_tokens
               AS total_tokens,
           user_prompt_count AS prompt_count, duration_seconds * 1000 AS duration_ms
    FROM session_stats";

/// Read what the stored row of `session_id` adds to the rollups; `None` without a row.
/// An archived session is not left out: its row still says what archiving took away.
pub async fn read_contribution(
    conn: &mut SqliteConnection,
    session_id: &str,
) -> Result<Option<SessionContribution>, StageCError> {
    let sql = format!("{CONTRIBUTION_SQL} WHERE session_id = ?1");
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(session_id)
        .fetch_optional(conn)
        .await?)
}

/// Add a session to its global, project, branch and model rows, or take it away.
/// `sign` is 1 to add and -1 to take away:
/// `apply_contribution(&mut tx, &contribution, -1).await?`
pub async fn apply_contribution(
    conn: &mut SqliteConnection,
    c: &SessionContribution,
    sign: i64,
) -> Result<(), StageCError> {
    let project = ("project_id", c.project_id.as_str());
    apply_dimension(conn, c, "global", &[], sign).await?;
    apply_dimension(conn, c, "project", &[project], sign).await?;
    if let Some(branch) = &c.git_branch {
        apply_dimension(conn, c, "branch", &[project, ("branch", branch)], sign).await?;
    }
    if let Some(model) = &c.primary_model {
        apply_dimension(conn, c, "model", &[("model_id", model)], sign).await?;
    }
    Ok(())
}

/// Apply `c` to the daily, weekly and monthly row of one dimension. `keys` are
/// the dimension's key columns with their values. A row that taking away leaves
/// without any value is deleted, so it is not listed as an empty project or model.
pub(super) async fn apply_dimension(
    conn: &mut SqliteConnection,
    c: &SessionContribution,
    dimension: &str,
    keys: &[(&str, &str)],
    sign: i64,
) -> Result<(), StageCError> {
    let key_columns: String = keys.iter().map(|(name, _)| format!(", {name}")).collect();
    let key_values = ", ?".repeat(keys.len());
    let same_keys: String = keys
        .iter()
        .map(|(name, _)| format!(" AND {name} = ?"))
        .collect();

    for (prefix, bucket) in [
        ("daily", Bucket::Daily),
        ("weekly", Bucket::Weekly),
        ("monthly", Bucket::Monthly),
    ] {
        let table = format!("{prefix}_{dimension}_stats");
        let period = bucket.period_start_unix(c.observed_at);

        let upsert = format!(
            "INSERT INTO {table} (period_start{key_columns}, session_count, total_tokens,
                 prompt_count, duration_sum_ms, duration_count)
             VALUES (?{key_values}, ?, ?, ?, ?, ?)
             ON CONFLICT(period_start{key_columns}) DO UPDATE SET
                 session_count   = session_count   + excluded.session_count,
                 total_tokens    = total_tokens    + excluded.total_tokens,
                 prompt_count    = prompt_count    + excluded.prompt_count,
                 duration_sum_ms = duration_sum_ms + excluded.duration_sum_ms,
                 duration_count  = duration_count  + excluded.duration_count"
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(upsert)).bind(period);
        for (_, value) in keys {
            query = query.bind(*value);
        }
        query
            .bind(sign)
            .bind(sign * c.total_tokens)
            .bind(sign * c.prompt_count)
            .bind(sign * c.duration_ms)
            .bind(if c.duration_ms > 0 { sign } else { 0 })
            .execute(&mut *conn)
            .await?;

        if sign < 0 {
            let delete = format!(
                "DELETE FROM {table} WHERE period_start = ?{same_keys}
                     AND session_count = 0 AND total_tokens = 0 AND total_cost_cents = 0
                     AND prompt_count = 0 AND file_count = 0
                     AND lines_added = 0 AND lines_removed = 0 AND commit_count = 0
                     AND commit_insertions = 0 AND commit_deletions = 0
                     AND duration_sum_ms = 0 AND duration_count = 0
                     AND reedit_rate_sum = 0 AND reedit_rate_count = 0"
            );
            let mut query = sqlx::query(sqlx::AssertSqlSafe(delete)).bind(period);
            for (_, value) in keys {
                query = query.bind(*value);
            }
            query.execute(&mut *conn).await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    async fn rollup_connection() -> SqliteConnection {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        for sql in claude_view_stats_rollup::stats_core::migrations::STATEMENTS {
            sqlx::raw_sql(*sql).execute(&mut conn).await.unwrap();
        }
        conn
    }

    fn contribution(git_branch: Option<&str>) -> SessionContribution {
        SessionContribution {
            project_id: "-Users-test-proj".to_string(),
            git_branch: git_branch.map(str::to_string),
            primary_model: Some("claude-opus-4-7".to_string()),
            observed_at: 1_776_609_000, // 2026-04-19T14:30:00Z
            total_tokens: 165,
            prompt_count: 3,
            duration_ms: 120_000,
        }
    }

    async fn branch_rows(conn: &mut SqliteConnection) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM daily_branch_stats")
            .fetch_one(conn)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn taking_a_session_away_restores_the_rows() {
        let mut conn = rollup_connection().await;
        let main = contribution(Some("main"));
        apply_contribution(&mut conn, &main, 1).await.unwrap();
        apply_contribution(&mut conn, &main, 1).await.unwrap();
        apply_contribution(&mut conn, &main, -1).await.unwrap();

        let row: (String, i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT date(period_start, 'unixepoch'), session_count, total_tokens, prompt_count,
                    duration_sum_ms, duration_count
             FROM daily_global_stats",
        )
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(row, ("2026-04-19".to_string(), 1, 165, 3, 120_000, 1));
        assert_eq!(branch_rows(&mut conn).await, 1);

        apply_contribution(&mut conn, &main, -1).await.unwrap();
        assert_eq!(branch_rows(&mut conn).await, 0, "an empty row is deleted");
    }

    #[tokio::test]
    async fn session_without_branch_has_no_branch_row() {
        let mut conn = rollup_connection().await;
        apply_contribution(&mut conn, &contribution(None), 1)
            .await
            .unwrap();
        assert_eq!(branch_rows(&mut conn).await, 0);
    }
}
