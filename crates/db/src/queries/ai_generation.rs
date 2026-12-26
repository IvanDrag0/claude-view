// crates/db/src/queries/ai_generation.rs
// AI generation statistics queries (token usage by model/project).
//
// Tokens and cost come from `session_usage` (written by indexer_parallel) and count on
// the day of the request; edited files count on the day of the session's last message.

use super::{AIGenerationStats, AggregateCostBreakdown, TokensByModel, TokensByProject};
use crate::{Database, DbResult};

/// Usage of one model, agents included.
pub struct ModelUsage {
    pub model_id: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_creation_tokens: i64,
    /// `None` when the model has no price.
    pub cost: Option<UsageCost>,
}

/// Cost in USD by kind of token, and what the cache saved.
pub struct UsageCost {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_creation: f64,
    pub cache_savings: f64,
}

type ModelUsageRow = (
    String,
    i64,
    i64,
    i64,
    i64,
    Option<f64>,
    Option<f64>,
    Option<f64>,
    Option<f64>,
    Option<f64>,
);

impl Database {
    // ========================================================================
    // AI Generation Statistics (for dashboard AI generation breakdown)
    // ========================================================================

    /// Get AI generation statistics with optional time range filter.
    pub async fn get_ai_generation_stats(
        &self,
        from: Option<i64>,
        to: Option<i64>,
        project: Option<&str>,
        branch: Option<&str>,
    ) -> DbResult<AIGenerationStats> {
        let from = from.unwrap_or(1);
        let to = to.unwrap_or(i64::MAX);

        let files_created: i64 = sqlx::query_scalar(
            r#"
                SELECT COALESCE(SUM(files_edited_count), 0)
                FROM valid_sessions
                WHERE last_message_at >= ?1
                  AND last_message_at <= ?2
                  AND (?3 IS NULL OR project_id = ?3
                       OR (git_root IS NOT NULL AND git_root <> '' AND git_root = ?3)
                       OR (project_path IS NOT NULL AND project_path <> '' AND project_path = ?3))
                  AND (?4 IS NULL OR git_branch = ?4)
                "#,
        )
        .bind(from)
        .bind(to)
        .bind(project)
        .bind(branch)
        .fetch_one(self.pool())
        .await?;

        let (total_input_tokens, total_output_tokens, cache_read_tokens, cache_creation_tokens): (
            i64,
            i64,
            i64,
            i64,
        ) = sqlx::query_as(
            r#"
            SELECT
                COALESCE(SUM(u.input_tokens), 0),
                COALESCE(SUM(u.output_tokens), 0),
                COALESCE(SUM(u.cache_read_tokens), 0),
                COALESCE(SUM(u.cache_creation_tokens), 0)
            FROM session_usage u
            JOIN valid_sessions s ON s.id = u.session_id
            WHERE u.usage_at >= ?1
              AND u.usage_at <= ?2
              AND (?3 IS NULL OR s.project_id = ?3
                   OR (s.git_root IS NOT NULL AND s.git_root <> '' AND s.git_root = ?3)
                   OR (s.project_path IS NOT NULL AND s.project_path <> '' AND s.project_path = ?3))
              AND (?4 IS NULL OR s.git_branch = ?4)
            "#,
        )
        .bind(from)
        .bind(to)
        .bind(project)
        .bind(branch)
        .fetch_one(self.pool())
        .await?;

        let mut tokens_by_model: Vec<TokensByModel> = self
            .get_per_model_token_breakdown(Some(from), Some(to), project, branch)
            .await?
            .into_iter()
            .map(|usage| TokensByModel {
                model: usage.model_id,
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
            })
            .collect();
        tokens_by_model.sort_by(|a, b| {
            (b.input_tokens + b.output_tokens).cmp(&(a.input_tokens + a.output_tokens))
        });

        let project_rows: Vec<(String, i64, i64)> = sqlx::query_as(
            r#"
            SELECT
                COALESCE(s.project_display_name, s.project_id) as project,
                SUM(u.input_tokens) as input_tokens,
                SUM(u.output_tokens) as output_tokens
            FROM session_usage u
            JOIN valid_sessions s ON s.id = u.session_id
            WHERE u.usage_at >= ?1
              AND u.usage_at <= ?2
              AND (?3 IS NULL OR s.project_id = ?3
                   OR (s.git_root IS NOT NULL AND s.git_root <> '' AND s.git_root = ?3)
                   OR (s.project_path IS NOT NULL AND s.project_path <> '' AND s.project_path = ?3))
              AND (?4 IS NULL OR s.git_branch = ?4)
            GROUP BY s.project_id
            ORDER BY SUM(u.input_tokens + u.output_tokens) DESC
            LIMIT 6
            "#,
        )
        .bind(from)
        .bind(to)
        .bind(project)
        .bind(branch)
        .fetch_all(self.pool())
        .await?;

        let tokens_by_project: Vec<TokensByProject> = if project_rows.len() > 5 {
            let mut result: Vec<TokensByProject> = project_rows
                .iter()
                .take(5)
                .map(|(project, input_tokens, output_tokens)| TokensByProject {
                    project: project.clone(),
                    input_tokens: *input_tokens,
                    output_tokens: *output_tokens,
                })
                .collect();

            let top5_input: i64 = result.iter().map(|p| p.input_tokens).sum();
            let top5_output: i64 = result.iter().map(|p| p.output_tokens).sum();
            let others_input = (total_input_tokens - top5_input).max(0);
            let others_output = (total_output_tokens - top5_output).max(0);

            if others_input > 0 || others_output > 0 {
                result.push(TokensByProject {
                    project: "Others".to_string(),
                    input_tokens: others_input,
                    output_tokens: others_output,
                });
            }
            result
        } else {
            project_rows
                .into_iter()
                .map(|(project, input_tokens, output_tokens)| TokensByProject {
                    project,
                    input_tokens,
                    output_tokens,
                })
                .collect()
        };

        Ok(AIGenerationStats {
            lines_added: 0,
            lines_removed: 0,
            files_created,
            total_input_tokens,
            total_output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
            tokens_by_model,
            tokens_by_project,
            cost: AggregateCostBreakdown::default(),
        })
    }

    /// Get the tokens and cost of each model, by all 4 token types.
    pub async fn get_per_model_token_breakdown(
        &self,
        from: Option<i64>,
        to: Option<i64>,
        project: Option<&str>,
        branch: Option<&str>,
    ) -> DbResult<Vec<ModelUsage>> {
        let from = from.unwrap_or(1);
        let to = to.unwrap_or(i64::MAX);

        let rows: Vec<ModelUsageRow> = sqlx::query_as(
            r#"
            SELECT u.model_id,
                   SUM(u.input_tokens),
                   SUM(u.output_tokens),
                   SUM(u.cache_read_tokens),
                   SUM(u.cache_creation_tokens),
                   SUM(u.input_cost_usd),
                   SUM(u.output_cost_usd),
                   SUM(u.cache_read_cost_usd),
                   SUM(u.cache_creation_cost_usd),
                   SUM(u.cache_savings_usd)
            FROM session_usage u
            JOIN valid_sessions s ON s.id = u.session_id
            WHERE u.model_id <> ''
              AND u.usage_at >= ?1
              AND u.usage_at <= ?2
              AND (?3 IS NULL OR s.project_id = ?3
                   OR (s.git_root IS NOT NULL AND s.git_root <> '' AND s.git_root = ?3)
                   OR (s.project_path IS NOT NULL AND s.project_path <> '' AND s.project_path = ?3))
              AND (?4 IS NULL OR s.git_branch = ?4)
            GROUP BY u.model_id
            "#,
        )
        .bind(from)
        .bind(to)
        .bind(project)
        .bind(branch)
        .fetch_all(self.pool())
        .await?;

        Ok(rows
            .into_iter()
            .map(|row| {
                // A model without a price has NULL in every cost column.
                let cost = match (row.5, row.6, row.7, row.8, row.9) {
                    (
                        Some(input),
                        Some(output),
                        Some(cache_read),
                        Some(cache_creation),
                        Some(cache_savings),
                    ) => Some(UsageCost {
                        input,
                        output,
                        cache_read,
                        cache_creation,
                        cache_savings,
                    }),
                    _ => None,
                };
                ModelUsage {
                    model_id: row.0,
                    input_tokens: row.1,
                    output_tokens: row.2,
                    cache_read_tokens: row.3,
                    cache_creation_tokens: row.4,
                    cost,
                }
            })
            .collect())
    }
}
