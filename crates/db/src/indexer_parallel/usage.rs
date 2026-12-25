// crates/db/src/indexer_parallel/usage.rs
// Usage of a session by time and model: the rows of `session_usage`.

use claude_view_core::pricing::{calculate_cost, ModelPricing};
use claude_view_core::{count_ai_lines, RawTurn};
use sqlx::SqliteConnection;
use std::collections::{BTreeMap, HashMap};

use super::cost::turn_tokens;
use super::types::RawInvocation;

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

/// Sum the requests and edits of a session per time step and model, each request
/// priced by itself. One without a time counts at `fallback_at`.
pub(crate) fn usage_rows(
    turns: &[RawTurn],
    invocations: &[RawInvocation],
    fallback_at: i64,
    pricing: &HashMap<String, ModelPricing>,
) -> Vec<UsageRow> {
    let mut rows: BTreeMap<(i64, &str), UsageRow> = BTreeMap::new();

    for turn in turns {
        let tokens = turn_tokens(turn);
        if tokens.input_tokens
            + tokens.output_tokens
            + tokens.cache_read_tokens
            + tokens.cache_creation_tokens
            == 0
        {
            continue;
        }
        let row = rows
            .entry((step(turn.timestamp.unwrap_or(fallback_at)), &turn.model_id))
            .or_default();
        row.input_tokens += tokens.input_tokens;
        row.output_tokens += tokens.output_tokens;
        row.cache_read_tokens += tokens.cache_read_tokens;
        row.cache_creation_tokens += tokens.cache_creation_tokens;

        let cost = calculate_cost(&tokens, Some(&turn.model_id), pricing);
        if !cost.has_unpriced_usage {
            for (sum, part) in [
                (&mut row.input_cost_usd, cost.input_cost_usd),
                (&mut row.output_cost_usd, cost.output_cost_usd),
                (&mut row.cache_read_cost_usd, cost.cache_read_cost_usd),
                (
                    &mut row.cache_creation_cost_usd,
                    cost.cache_creation_cost_usd,
                ),
                (&mut row.cache_savings_usd, cost.cache_savings_usd),
            ] {
                *sum.get_or_insert(0.0) += part;
            }
        }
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

    rows.into_iter()
        .map(|((usage_at, model_id), row)| UsageRow {
            usage_at,
            model_id: model_id.to_string(),
            ..row
        })
        .collect()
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
