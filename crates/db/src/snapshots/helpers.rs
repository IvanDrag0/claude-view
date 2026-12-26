// crates/db/src/snapshots/helpers.rs
//! Helper functions for snapshot date handling and unit conversions.

use super::types::{DailyTrendPoint, TimeRange};
use crate::{Database, DbResult};
use jiff::ZonedDateTime;
use std::collections::BTreeMap;

/// Fill gaps in sparse trend data so every date in [from, to] has an entry.
/// Days with no sessions get a zero-value DailyTrendPoint.
/// For unbounded ranges (All) where from..to spans > 366 days, only fills
/// from the first data point to `to` to avoid generating thousands of empty days.
pub(crate) fn fill_date_gaps(
    sparse: Vec<DailyTrendPoint>,
    from: &str,
    to: &str,
) -> Vec<DailyTrendPoint> {
    if sparse.is_empty() {
        return sparse;
    }
    let Ok(mut start) = jiff::civil::Date::strptime("%Y-%m-%d", from) else {
        return sparse;
    };
    let Ok(end) = jiff::civil::Date::strptime("%Y-%m-%d", to) else {
        return sparse;
    };
    if start > end {
        return sparse;
    }

    // For very wide ranges (e.g. "All" starting from 1970), only fill from
    // the first actual data point to avoid thousands of empty entries.
    let span_days = end.duration_since(start).as_secs() / 86_400;
    if span_days > 366
        && let Ok(first) = jiff::civil::Date::strptime("%Y-%m-%d", &sparse[0].date)
    {
        start = first;
    }

    // Build a lookup from date string -> existing data point
    let mut by_date: std::collections::HashMap<String, DailyTrendPoint> =
        sparse.into_iter().map(|p| (p.date.clone(), p)).collect();

    let mut result = Vec::new();
    let mut current = start;
    while current <= end {
        let date_str = current.strftime("%Y-%m-%d").to_string();
        let point = by_date
            .remove(&date_str)
            .unwrap_or_else(|| DailyTrendPoint::empty(date_str));
        result.push(point);
        let Ok(next) = current.tomorrow() else { break };
        current = next;
    }
    result
}

/// Convert real USD totals to whole cents.
pub(crate) fn usd_to_cents(total_cost_usd: f64) -> i64 {
    (total_cost_usd * 100.0).round() as i64
}

/// Convert optional USD totals to cents.
///
/// `SUM(total_cost_usd)` returns NULL when there are no priced rows.
/// We keep the legacy integer snapshot shape and map NULL to 0 cents.
pub(crate) fn usd_opt_to_cents(total_cost_usd: Option<f64>, _sessions_count: i64) -> i64 {
    total_cost_usd.map(usd_to_cents).unwrap_or(0)
}

/// What was used and changed in a period.
#[derive(Debug, Default)]
pub(crate) struct Usage {
    pub tokens_used: i64,
    pub cost_usd: f64,
    pub lines_added: i64,
    pub lines_removed: i64,
}

/// Usage of each local day in [from, to] (`YYYY-MM-DD`), on the day of the request
/// or edit. A day without usage has no entry.
pub(crate) async fn usage_by_day(
    executor: impl sqlx::SqliteExecutor<'_>,
    from: &str,
    to: &str,
    project_id: Option<&str>,
    branch: Option<&str>,
) -> DbResult<BTreeMap<String, Usage>> {
    let rows: Vec<(String, i64, f64, i64, i64)> = sqlx::query_as(
        r#"
        SELECT
            date(u.usage_at, 'unixepoch', 'localtime'),
            SUM(u.input_tokens + u.output_tokens),
            COALESCE(SUM(u.input_cost_usd + u.output_cost_usd + u.cache_read_cost_usd + u.cache_creation_cost_usd), 0.0),
            SUM(u.ai_lines_added),
            SUM(u.ai_lines_removed)
        FROM session_usage u
        JOIN valid_sessions s ON s.id = u.session_id
        WHERE u.usage_at >= unixepoch(?1, 'utc')
          AND u.usage_at < unixepoch(?2, '+1 day', 'utc')
          AND (?3 IS NULL OR s.project_id = ?3 OR (s.git_root IS NOT NULL AND s.git_root <> '' AND s.git_root = ?3) OR (s.project_path IS NOT NULL AND s.project_path <> '' AND s.project_path = ?3))
          AND (?4 IS NULL OR s.git_branch = ?4)
        GROUP BY 1
        "#,
    )
    .bind(from)
    .bind(to)
    .bind(project_id)
    .bind(branch)
    .fetch_all(executor)
    .await?;

    Ok(rows
        .into_iter()
        .map(
            |(date, tokens_used, cost_usd, lines_added, lines_removed)| {
                let usage = Usage {
                    tokens_used,
                    cost_usd,
                    lines_added,
                    lines_removed,
                };
                (date, usage)
            },
        )
        .collect())
}

impl Database {
    /// `usage_by_day` summed over the whole range.
    pub(crate) async fn usage_total(
        &self,
        from: &str,
        to: &str,
        project_id: Option<&str>,
        branch: Option<&str>,
    ) -> DbResult<Usage> {
        let days = usage_by_day(self.pool(), from, to, project_id, branch).await?;
        Ok(days.into_values().fold(Usage::default(), |sum, day| Usage {
            tokens_used: sum.tokens_used + day.tokens_used,
            cost_usd: sum.cost_usd + day.cost_usd,
            lines_added: sum.lines_added + day.lines_added,
            lines_removed: sum.lines_removed + day.lines_removed,
        }))
    }

    /// Convert TimeRange to (from, to) date strings.
    pub(crate) fn date_range_from_time_range(
        &self,
        range: TimeRange,
        from_date: Option<&str>,
        to_date: Option<&str>,
    ) -> (String, String) {
        match range {
            TimeRange::Today => {
                let today = ZonedDateTime::now().strftime("%Y-%m-%d").to_string();
                (today.clone(), today)
            }
            TimeRange::Custom => {
                let from = from_date.unwrap_or("1970-01-01").to_string();
                let to = to_date
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| ZonedDateTime::now().strftime("%Y-%m-%d").to_string());
                (from, to)
            }
            TimeRange::All => (
                "1970-01-01".to_string(),
                ZonedDateTime::now().strftime("%Y-%m-%d").to_string(),
            ),
            _ => {
                let days = range.days_back().unwrap_or(7);
                let from = (ZonedDateTime::now() - jiff::SignedDuration::from_hours(days * 24))
                    .strftime("%Y-%m-%d")
                    .to_string();
                let to = ZonedDateTime::now().strftime("%Y-%m-%d").to_string();
                (from, to)
            }
        }
    }
}
