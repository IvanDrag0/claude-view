//! GET /api/sessions — JSONL-first list handler with DB enrichment.
//!
//! Pipeline:
//!   1. SessionCatalog filter (project, time window) — in-memory, cheap.
//!   2. Optional `q` text search — intersects IDs from grep over JSONL
//!      via `search_service::search_files`.
//!   3. `SessionStatsCache::read` for every surviving candidate — parses
//!      only the JSONL files that are new or changed.
//!   4. `enrichment::fetch_enrichments` — bulk DB lookup for archived_at,
//!      commit_count, skills_used, reedit_rate, and the cost and tokens of the
//!      session with its agents (single query via json_each).
//!   5. Apply filters/sort/pagination in Rust, return `SessionsListResponse`.
//!
//! The DB is no longer the primary source for session metadata — it is
//! only consulted for user state (archive), git correlation (commit_count),
//! classifier output (skills_used), and cost and tokens, which span several
//! files. Every other field comes from the JSONL file via `session_stats`.

use std::sync::{Arc, LazyLock};

use axum::extract::{Query, State};
use axum::Json;
use claude_view_core::session_catalog::{Filter as CatFilter, Sort as CatSort};
use claude_view_core::session_stats_cache::SessionStatsCache;
use claude_view_core::SessionInfo;

use crate::error::{ApiError, ApiResult};
use crate::search_service::comma_list;
use crate::state::AppState;

use super::enrichment::{apply_stored_usage, fetch_enrichments, SessionEnrichment};
use super::foreign;
use super::helpers::build_session_info;
use super::types::{
    SessionListItem, SessionsListQuery, SessionsListResponse, VALID_FILTERS, VALID_SORTS,
};

/// Stats of the transcripts parsed so far, shared by all requests.
static SESSION_STATS: LazyLock<SessionStatsCache> = LazyLock::new(SessionStatsCache::default);

/// GET /api/sessions — list sessions with filter/sort/search.
///
/// See the module docstring for the pipeline. See
/// [`SessionsListQuery`](super::types::SessionsListQuery) for the full set
/// of supported parameters.
#[utoipa::path(get, path = "/api/sessions", tag = "sessions",
    params(SessionsListQuery),
    responses(
        (status = 200, description = "Paginated session list", body = SessionsListResponse),
        (status = 400, description = "Invalid filter or sort parameter"),
    )
)]
pub async fn list_sessions(
    State(state): State<Arc<AppState>>,
    Query(query): Query<SessionsListQuery>,
) -> ApiResult<Json<SessionsListResponse>> {
    let filter = query.filter.clone().unwrap_or_else(|| "all".to_string());
    let sort = query.sort.clone().unwrap_or_else(|| "recent".to_string());
    let limit = query.limit.unwrap_or(30).max(1);
    let offset = query.offset.unwrap_or(0).max(0);

    if !VALID_FILTERS.contains(&filter.as_str()) {
        return Err(ApiError::BadRequest(format!(
            "Invalid filter '{}'. Valid options: {}",
            filter,
            VALID_FILTERS.join(", ")
        )));
    }
    if !VALID_SORTS.contains(&sort.as_str()) {
        return Err(ApiError::BadRequest(format!(
            "Invalid sort '{}'. Valid options: {}",
            sort,
            VALID_SORTS.join(", ")
        )));
    }

    // Map legacy single-value `filter` into the structured boolean filters.
    let has_commits_param = match (query.has_commits, filter.as_str()) {
        (Some(v), _) => Some(v),
        (None, "has_commits") => Some(true),
        _ => None,
    };
    let high_reedit_param = match (query.high_reedit, filter.as_str()) {
        (Some(v), _) => Some(v),
        (None, "high_reedit") => Some(true),
        _ => None,
    };
    let min_duration_param = match (query.min_duration, filter.as_str()) {
        (Some(v), _) => Some(v),
        (None, "long_session") => Some(1800),
        _ => None,
    };

    // Provider filter: "claude-code" addresses the native pipeline; any
    // other id addresses a foreign agent (codex, cursor, …).
    let providers_filter = foreign::parse_providers_param(query.providers.as_deref());
    let include_claude = providers_filter
        .as_deref()
        .is_none_or(|list| list.iter().any(|p| p == foreign::CLAUDE_PROVIDER_ID));

    // 1. Catalog filter (project, time window). Catalog rows are in memory.
    let cat_filter = CatFilter {
        project_id: query.project.clone(),
        min_last_ts: query.time_after,
        max_last_ts: query.time_before,
    };
    let mut candidate_rows = if include_claude {
        state
            .session_catalog
            .list(&cat_filter, CatSort::LastTsDesc, usize::MAX)
    } else {
        Vec::new()
    };
    let show_archived = query.show_archived.unwrap_or(false);
    if include_claude && show_archived {
        candidate_rows.extend(state.session_catalog.list_archived(&cat_filter));
    }

    // 2. Optional text search via grep — intersect IDs with catalog.
    if let Some(q_trimmed) = query.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let search_filters = crate::search_service::SearchFilters {
            projects: query.project.iter().cloned().collect(),
            branches: comma_list(query.branches.as_deref()),
            models: comma_list(query.models.as_deref()),
            after: query.time_after,
            before: query.time_before,
            ..Default::default()
        };
        match crate::search_service::search_files(
            &state,
            q_trimmed,
            search_filters,
            usize::MAX,
            0,
            true,
            show_archived,
        )
        .await
        {
            Ok(resp) => {
                let hits: std::collections::HashSet<String> =
                    resp.sessions.into_iter().map(|s| s.session_id).collect();
                candidate_rows.retain(|row| hits.contains(&row.id));
            }
            Err(e) => {
                tracing::warn!(error = %e, "Unified search failed; returning empty set for q");
                candidate_rows.clear();
            }
        }
    }

    // 3. Read the JSONL stats of every candidate. Skips rows whose file
    //    can't be parsed (deleted/corrupt JSONL) — those never reach the UI.
    let state_for_stats = Arc::clone(&state);
    let mut enriched: Vec<SessionInfo> = tokio::task::spawn_blocking(move || {
        SESSION_STATS.drop_unlisted(&state_for_stats.session_catalog);
        candidate_rows
            .iter()
            .zip(SESSION_STATS.read(&candidate_rows))
            .filter_map(|(row, stats)| Some(build_session_info(row, &*stats?)))
            .collect()
    })
    .await
    .map_err(|e| ApiError::Internal(format!("Session stats join: {e}")))?;

    // 3b. Foreign-provider sessions (Codex, Cursor, OpenCode, …) — parsed
    //     via the ForeignCatalog's fingerprint cache; spawn_blocking keeps
    //     first-population file I/O off the async runtime.
    {
        let state_for_foreign = Arc::clone(&state);
        let query_for_foreign = SessionsListQuery {
            project: query.project.clone(),
            time_after: query.time_after,
            time_before: query.time_before,
            q: query.q.clone(),
            ..Default::default()
        };
        let providers_for_task = providers_filter.clone();
        // Degrade, never propagate: a panic anywhere in the foreign side
        // (JoinError) must not take down the CC session list. Broken foreign
        // data costs only its own rows.
        let foreign_infos = tokio::task::spawn_blocking(move || {
            foreign::list_foreign(
                &state_for_foreign,
                &query_for_foreign,
                providers_for_task.as_deref(),
            )
        })
        .await
        .unwrap_or_else(|e| {
            tracing::error!(error = %e, "foreign session listing panicked; serving CC sessions only");
            Vec::new()
        });
        enriched.extend(foreign_infos);
    }

    // 4. Layer DB-only fields (archive, commits, skills, reedit_rate, usage).
    let candidate_ids: Vec<String> = enriched.iter().map(|s| s.id.clone()).collect();
    let enrichment_map = fetch_enrichments(&state.db, &candidate_ids)
        .await
        .map_err(ApiError::from)?;
    for info in &mut enriched {
        apply_stored_usage(info, enrichment_map.get(&info.id));
    }

    // 5. Filter + sort + paginate in Rust.
    let models_filter = comma_list(query.models.as_deref());
    // Config-dir profile filter ("default", "work", …). A session indexed
    // before attribution existed has an empty profile and is excluded whenever
    // the filter is active, the same way an unknown model is.
    let profiles_filter: Vec<String> = query
        .profiles
        .as_deref()
        .map(|s| {
            s.split(',')
                .map(|p| p.trim().to_string())
                .filter(|p| !p.is_empty())
                .collect()
        })
        .unwrap_or_default();
    // Branches filter splits the `~` NO_BRANCH_SENTINEL out of the named list:
    // matches sessions whose git_branch is NULL. Named entries match the
    // stored branch string exactly. Mixed ("~,main") means NULL OR main.
    let branches_filter_raw = comma_list(query.branches.as_deref());
    let branches_include_none = branches_filter_raw
        .iter()
        .any(|b| b == claude_view_core::NO_BRANCH_SENTINEL);
    let branches_named: Vec<String> = branches_filter_raw
        .iter()
        .filter(|b| b.as_str() != claude_view_core::NO_BRANCH_SENTINEL)
        .cloned()
        .collect();
    let branches_filter_active = !branches_filter_raw.is_empty();
    let archive_dir = claude_view_core::paths::archive_dir();
    let has_skills_param = query.has_skills;
    let min_files_param = query.min_files;
    let min_tokens_param = query.min_tokens;

    let filtered: Vec<SessionInfo> = enriched
        .drain(..)
        .filter(|info| {
            let default_enrichment = SessionEnrichment::default();
            let enr = enrichment_map.get(&info.id).unwrap_or(&default_enrichment);

            // Archive mode: show_archived=true → only archived; false/None → exclude archived.
            // When a session also has a file in the archive folder, its flag belongs
            // to that file and not to the newer copy in the projects folder.
            let is_archived = std::path::Path::new(&info.file_path).starts_with(&archive_dir)
                || (enr.archived_at.is_some()
                    && state.session_catalog.get_archived(&info.id).is_none());
            if show_archived {
                if !is_archived {
                    return false;
                }
            } else if is_archived {
                return false;
            }

            if let Some(true) = has_commits_param
                && enr.commit_count == 0
            {
                return false;
            }
            if let Some(false) = has_commits_param
                && enr.commit_count > 0
            {
                return false;
            }
            if let Some(true) = has_skills_param
                && enr.skills_used.is_empty()
            {
                return false;
            }
            if let Some(false) = has_skills_param
                && !enr.skills_used.is_empty()
            {
                return false;
            }
            if let Some(true) = high_reedit_param
                && enr.reedit_rate <= 0.2
            {
                return false;
            }
            if let Some(min) = min_duration_param
                && (info.duration_seconds as i64) < min
            {
                return false;
            }
            if let Some(min) = min_files_param
                && ((info.files_read_count + info.files_edited_count) as i64) < min
            {
                return false;
            }
            if let Some(min) = min_tokens_param {
                let total =
                    info.total_input_tokens.unwrap_or(0) + info.total_output_tokens.unwrap_or(0);
                if (total as i64) < min {
                    return false;
                }
            }
            if !models_filter.is_empty() {
                let primary = info.primary_model.as_deref().unwrap_or("");
                if !models_filter.iter().any(|m| m == primary) {
                    return false;
                }
            }
            if !profiles_filter.is_empty() && !profiles_filter.contains(&info.profile) {
                return false;
            }
            if branches_filter_active {
                let matched = match &info.git_branch {
                    None => branches_include_none,
                    Some(b) => branches_named.iter().any(|n| n == b),
                };
                if !matched {
                    return false;
                }
            }

            true
        })
        .collect();

    // Newest first, with the id breaking ties so that equal requests list
    // equal sessions in the same order. The sorts below keep it among equals.
    let mut sorted = filtered;
    sorted.sort_by(|a, b| (b.modified_at, &a.id).cmp(&(a.modified_at, &b.id)));
    match sort.as_str() {
        "tokens" => sorted.sort_by(|a, b| {
            let ka = a.total_input_tokens.unwrap_or(0) + a.total_output_tokens.unwrap_or(0);
            let kb = b.total_input_tokens.unwrap_or(0) + b.total_output_tokens.unwrap_or(0);
            kb.cmp(&ka)
        }),
        "prompts" => sorted.sort_by_key(|a| std::cmp::Reverse(a.user_prompt_count)),
        "files_edited" => sorted.sort_by_key(|a| std::cmp::Reverse(a.files_edited_count)),
        "duration" => sorted.sort_by_key(|a| std::cmp::Reverse(a.duration_seconds)),
        _ => {} // recent
    }

    let total = sorted.len();
    let sessions: Vec<SessionListItem> = sorted
        .into_iter()
        .skip(offset as usize)
        .take(limit as usize)
        .map(|info| SessionListItem {
            info,
            archived: show_archived,
        })
        .collect();
    let has_more = (offset as usize + limit as usize) < total;

    Ok(Json(SessionsListResponse {
        sessions,
        total,
        has_more,
        filter,
        sort,
    }))
}
