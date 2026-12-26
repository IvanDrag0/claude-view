// crates/db/src/indexer_parallel/usage.rs
// Usage of a session by time and model: the rows of `session_usage`.

use claude_view_core::pricing::{
    calculate_cost, calculate_cost_of_sum, load_pricing, CostBreakdown, ModelPricing, TokenUsage,
};
use claude_view_core::{count_ai_lines, RawTurn};
use sqlx::sqlite::SqliteRow;
use sqlx::{Row, SqliteConnection};
use std::collections::{BTreeMap, HashMap};

use super::cost::turn_tokens;
use super::types::RawInvocation;
use crate::{Database, DbResult};

/// Length of one time step, in seconds. Midnight of every time zone starts a step.
const STEP_SECONDS: i64 = 900;

/// What a session used of one model in one time step. Changed lines have a row of
/// their own, with an empty `model_id`.
#[derive(Debug, Clone, Default)]
pub(crate) struct UsageRow {
    pub usage_at: i64,
    pub model_id: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    /// The costs are `None` when the model has no price.
    pub input_cost_usd: Option<f64>,
    pub output_cost_usd: Option<f64>,
    pub cache_read_cost_usd: Option<f64>,
    pub cache_creation_cost_usd: Option<f64>,
    pub cache_savings_usd: Option<f64>,
    pub ai_lines_added: u32,
    pub ai_lines_removed: u32,
}

impl UsageRow {
    fn add(&mut self, tokens: &TokenUsage, cost: &CostBreakdown) {
        self.input_tokens += tokens.input_tokens;
        self.output_tokens += tokens.output_tokens;
        self.cache_read_tokens += tokens.cache_read_tokens;
        self.cache_creation_tokens += tokens.cache_creation_tokens;
        if cost.has_unpriced_usage {
            return;
        }
        for (sum, part) in [
            (&mut self.input_cost_usd, cost.input_cost_usd),
            (&mut self.output_cost_usd, cost.output_cost_usd),
            (&mut self.cache_read_cost_usd, cost.cache_read_cost_usd),
            (
                &mut self.cache_creation_cost_usd,
                cost.cache_creation_cost_usd,
            ),
            (&mut self.cache_savings_usd, cost.cache_savings_usd),
        ] {
            *sum.get_or_insert(0.0) += part;
        }
    }

    /// The four cost parts together, `None` without a price.
    fn cost_usd(&self) -> Option<f64> {
        Some(
            self.input_cost_usd?
                + self.output_cost_usd?
                + self.cache_read_cost_usd?
                + self.cache_creation_cost_usd?,
        )
    }
}

type RowMap<'a> = BTreeMap<(i64, &'a str), UsageRow>;

fn into_rows(rows: RowMap) -> Vec<UsageRow> {
    rows.into_iter()
        .map(|((usage_at, model_id), row)| UsageRow {
            usage_at,
            model_id: model_id.to_string(),
            ..row
        })
        .collect()
}

fn has_tokens(tokens: &TokenUsage) -> bool {
    tokens.input_tokens
        + tokens.output_tokens
        + tokens.cache_read_tokens
        + tokens.cache_creation_tokens
        > 0
}

/// Sum the requests and edits of a session per time step and model, each request
/// priced by itself. One without a time counts at `fallback_at`.
pub(crate) fn usage_rows(
    turns: &[RawTurn],
    invocations: &[RawInvocation],
    fallback_at: i64,
    pricing: &HashMap<String, ModelPricing>,
) -> Vec<UsageRow> {
    let mut rows = RowMap::new();

    for turn in turns {
        let tokens = turn_tokens(turn);
        if !has_tokens(&tokens) {
            continue;
        }
        let cost = calculate_cost(&tokens, Some(&turn.model_id), pricing);
        rows.entry((step(turn.timestamp.unwrap_or(fallback_at)), &turn.model_id))
            .or_default()
            .add(&tokens, &cost);
    }

    for invocation in invocations {
        let Some(input) = &invocation.input else {
            continue;
        };
        let lines = count_ai_lines([(invocation.name.as_str(), input)]);
        if lines.lines_added + lines.lines_removed == 0 {
            continue;
        }
        // The parser stores 0 for a call without a time.
        let at = match invocation.timestamp {
            0 => fallback_at,
            at => at,
        };
        let row = rows.entry((step(at), "")).or_default();
        row.ai_lines_added += lines.lines_added;
        row.ai_lines_removed += lines.lines_removed;
    }

    into_rows(rows)
}

fn step(at: i64) -> i64 {
    at - at.rem_euclid(STEP_SECONDS)
}

/// Store `rows` as the whole usage of a session, inside the caller's transaction.
pub(crate) async fn replace_usage(
    tx: &mut SqliteConnection,
    session_id: &str,
    rows: &[UsageRow],
) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM session_usage WHERE session_id = ?1")
        .bind(session_id)
        .execute(&mut *tx)
        .await?;
    for row in rows {
        sqlx::query(
            "INSERT INTO session_usage (session_id, usage_at, model_id, \
             input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens, \
             input_cost_usd, output_cost_usd, cache_read_cost_usd, cache_creation_cost_usd, \
             cache_savings_usd, ai_lines_added, ai_lines_removed) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        )
        .bind(session_id)
        .bind(row.usage_at)
        .bind(&row.model_id)
        .bind(row.input_tokens as i64)
        .bind(row.output_tokens as i64)
        .bind(row.cache_read_tokens as i64)
        .bind(row.cache_creation_tokens as i64)
        .bind(row.input_cost_usd)
        .bind(row.output_cost_usd)
        .bind(row.cache_read_cost_usd)
        .bind(row.cache_creation_cost_usd)
        .bind(row.cache_savings_usd)
        .bind(row.ai_lines_added)
        .bind(row.ai_lines_removed)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

/// Totals of a stored session that has no usage rows.
struct StoredSession {
    session_id: String,
    last_message_at: i64,
    primary_model: String,
    per_model_tokens_json: String,
    total: TokenUsage,
    ai_lines_added: u32,
    ai_lines_removed: u32,
}

impl<'r> sqlx::FromRow<'r, SqliteRow> for StoredSession {
    fn from_row(row: &'r SqliteRow) -> Result<Self, sqlx::Error> {
        let count = |column: &str| row.try_get::<i64, _>(column).map(|n| n as u64);
        Ok(Self {
            session_id: row.try_get("session_id")?,
            last_message_at: row.try_get("last_message_at")?,
            primary_model: row.try_get("primary_model")?,
            per_model_tokens_json: row.try_get("per_model_tokens_json")?,
            total: TokenUsage {
                input_tokens: count("total_input_tokens")?,
                output_tokens: count("total_output_tokens")?,
                cache_read_tokens: count("cache_read_tokens")?,
                cache_creation_tokens: count("cache_creation_tokens")?,
                cache_creation_5m_tokens: count("cache_creation_5m_tokens")?,
                cache_creation_1hr_tokens: count("cache_creation_1hr_tokens")?,
                total_tokens: 0,
            },
            ai_lines_added: row.try_get("ai_lines_added")?,
            ai_lines_removed: row.try_get("ai_lines_removed")?,
        })
    }
}

/// A session without tokens and lines has nothing to fill and is never listed.
const WITHOUT_USAGE: &str = "SELECT session_id, COALESCE(last_message_at, 0) AS last_message_at, \
     COALESCE(primary_model, '') AS primary_model, per_model_tokens_json, \
     total_input_tokens, total_output_tokens, cache_read_tokens, cache_creation_tokens, \
     cache_creation_5m_tokens, cache_creation_1hr_tokens, ai_lines_added, ai_lines_removed \
     FROM session_stats s \
     WHERE total_input_tokens + total_output_tokens + cache_read_tokens + cache_creation_tokens \
           + ai_lines_added + ai_lines_removed > 0 \
       AND NOT EXISTS (SELECT 1 FROM session_usage u WHERE u.session_id = s.session_id)";

/// Give usage rows to stored sessions that have none: their transcript is gone, or
/// they came from a backup. All of it counts at the session's last message, at the
/// models' normal rates. Returns how many sessions got rows.
///
/// Every scan calls it; call it yourself after writing `session_stats` by hand:
/// `fill_missing_usage(&db).await?`
pub async fn fill_missing_usage(db: &Database) -> DbResult<usize> {
    // Usually there is nothing to fill, and then this takes no write lock.
    let missing: Vec<StoredSession> = sqlx::query_as(WITHOUT_USAGE).fetch_all(db.pool()).await?;
    if missing.is_empty() {
        return Ok(0);
    }

    let pricing = load_pricing();
    let mut tx = db.pool().begin_with("BEGIN IMMEDIATE").await?;
    // Read again: a scan may have stored some of them in the meantime.
    let missing: Vec<StoredSession> = sqlx::query_as(WITHOUT_USAGE).fetch_all(&mut *tx).await?;
    for session in &missing {
        let rows = stored_usage_rows(session, &pricing);
        replace_usage(&mut tx, &session.session_id, &rows).await?;

        let costs: Option<Vec<f64>> = rows
            .iter()
            .filter(|row| !row.model_id.is_empty())
            .map(UsageRow::cost_usd)
            .collect();
        if let Some(costs) = costs
            && !costs.is_empty()
        {
            sqlx::query("UPDATE session_stats SET total_cost_usd = ?2 WHERE session_id = ?1")
                .bind(&session.session_id)
                .bind(costs.iter().sum::<f64>())
                .execute(&mut *tx)
                .await?;
        }
    }
    tx.commit().await?;
    Ok(missing.len())
}

fn stored_usage_rows(
    session: &StoredSession,
    pricing: &HashMap<String, ModelPricing>,
) -> Vec<UsageRow> {
    let total = &session.total;
    // Rows of older versions have no tokens per model, or leave the agents out.
    let mut models: HashMap<String, TokenUsage> =
        serde_json::from_str(&session.per_model_tokens_json).unwrap_or_default();
    let adds_up =
        |tokens: fn(&TokenUsage) -> u64| models.values().map(tokens).sum::<u64>() == tokens(total);
    if !(adds_up(|t| t.input_tokens)
        && adds_up(|t| t.output_tokens)
        && adds_up(|t| t.cache_read_tokens)
        && adds_up(|t| t.cache_creation_tokens))
    {
        models = HashMap::from([(session.primary_model.clone(), total.clone())]);
    }

    let usage_at = step(session.last_message_at);
    let mut rows = RowMap::new();
    for (model, tokens) in models.iter().filter(|(_, tokens)| has_tokens(tokens)) {
        let cost = calculate_cost_of_sum(tokens, model, pricing);
        rows.entry((usage_at, model))
            .or_default()
            .add(tokens, &cost);
    }
    if session.ai_lines_added + session.ai_lines_removed > 0 {
        let row = rows.entry((usage_at, "")).or_default();
        row.ai_lines_added = session.ai_lines_added;
        row.ai_lines_removed = session.ai_lines_removed;
    }
    into_rows(rows)
}
