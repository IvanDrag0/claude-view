//! Lightweight SQLite pre-filter for search.
//!
//! Returns session IDs matching structured filters (project, branch, model, path, skill, date).
//! Used by the search handler to narrow the file set before grep runs.

use crate::{Database, DbResult};
use claude_view_core::NO_BRANCH_SENTINEL;
use std::collections::HashSet;

/// Structured filters for search pre-filtering.
/// An empty list or None means no filter on that dimension.
#[derive(Debug, Default, PartialEq)]
pub struct SearchPrefilter {
    /// Sessions of any of these projects, each given by name, folder, git root or id.
    pub projects: Vec<String>,
    /// Sessions on any of these branches; "~" stands for no branch.
    pub branches: Vec<String>,
    /// Sessions whose primary model is any of these.
    pub models: Vec<String>,
    /// Sessions that touched a file matching each of these parts of a path.
    pub paths: Vec<String>,
    /// Sessions that used all of these skills.
    pub skills: Vec<String>,
    pub after: Option<i64>,  // Unix timestamp, inclusive, on last_message_at
    pub before: Option<i64>, // Unix timestamp, inclusive, on last_message_at
}

impl SearchPrefilter {
    /// Returns true if no filters are set (caller can skip SQLite entirely).
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

impl Database {
    /// Return session IDs matching structured filters.
    ///
    /// Uses the polymorphic project filter pattern (CLAUDE.md Hard Rule):
    /// checks `project_id`, `git_root`, `project_path` and `project_display_name`
    /// for any project filter value.
    ///
    /// Column name mapping (actual schema):
    /// - branch  → `git_branch`
    /// - model   → `primary_model`
    /// - path    → `files_touched`
    /// - skill   → `skills_used`
    /// - after/before → `last_message_at`
    pub async fn search_prefilter_session_ids(
        &self,
        filter: &SearchPrefilter,
    ) -> DbResult<HashSet<String>> {
        let mut qb = sqlx::QueryBuilder::new("SELECT session_id FROM session_stats WHERE 1=1");

        if !filter.projects.is_empty() {
            // The sidebar sends an encoded `project_id` or a git root; people type the name.
            qb.push(" AND EXISTS (SELECT 1 FROM json_each(");
            qb.push_bind(json_list(&filter.projects));
            qb.push(") WHERE value IN (project_id, git_root, project_path, project_display_name))");
        }

        if !filter.branches.is_empty() {
            qb.push(" AND COALESCE(NULLIF(git_branch, ''), ");
            qb.push_bind(NO_BRANCH_SENTINEL);
            qb.push(") IN (SELECT value FROM json_each(");
            qb.push_bind(json_list(&filter.branches));
            qb.push("))");
        }

        if !filter.models.is_empty() {
            qb.push(" AND primary_model IN (SELECT value FROM json_each(");
            qb.push_bind(json_list(&filter.models));
            qb.push("))");
        }

        for path in &filter.paths {
            // Either slash matches, and so does any part of the path.
            qb.push(
                r" AND EXISTS (SELECT 1 FROM json_each(files_touched)
                   WHERE instr(lower(replace(value, '\', '/')), ",
            );
            qb.push_bind(path.replace('\\', "/").to_ascii_lowercase());
            qb.push(") > 0)");
        }

        for skill in &filter.skills {
            qb.push(" AND ");
            qb.push_bind(skill);
            qb.push(" IN (SELECT value FROM json_each(skills_used))");
        }

        if let Some(after) = filter.after {
            qb.push(" AND last_message_at >= ");
            qb.push_bind(after);
        }

        if let Some(before) = filter.before {
            qb.push(" AND last_message_at <= ");
            qb.push_bind(before);
        }

        let rows: Vec<(String,)> = qb.build_query_as().fetch_all(self.pool()).await?;

        Ok(rows.into_iter().map(|(id,)| id).collect())
    }
}

fn json_list(values: &[String]) -> String {
    serde_json::to_string(values).expect("a list of strings serializes")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Database;

    /// Insert three test sessions with different projects/branches/models.
    /// `file_path` must be NOT NULL UNIQUE so each row gets a distinct value.
    async fn setup_db() -> Database {
        let db = Database::new_in_memory().await.unwrap();
        sqlx::query(
            "INSERT INTO session_stats (session_id, source_content_hash, source_size, parser_version, stats_version, indexed_at, project_id, git_root, git_branch, primary_model, file_path, last_message_at)
             VALUES
             ('s1', X'00', 0, 1, 4, 0, 'proj-a', '/dev/proj-a', 'main',   'claude-3-opus-20240229',   '/dev/proj-a/s1.jsonl', 1710000100),
             ('s2', X'00', 0, 1, 4, 0, 'proj-a', '/dev/proj-a', 'feat',   'claude-3-5-sonnet-20241022', '/dev/proj-a/s2.jsonl', 1710000200),
             ('s3', X'00', 0, 1, 4, 0, 'proj-b', '/dev/proj-b', 'main',   'claude-3-opus-20240229',   '/dev/proj-b/s3.jsonl', 1710000300)",
        )
        .execute(db.pool())
        .await
        .unwrap();
        db
    }

    #[tokio::test]
    async fn test_prefilter_no_filters_returns_all() {
        let db = setup_db().await;
        let ids = db
            .search_prefilter_session_ids(&SearchPrefilter::default())
            .await
            .unwrap();
        assert_eq!(ids.len(), 3);
    }

    #[tokio::test]
    async fn test_prefilter_by_project_uses_git_root() {
        let db = setup_db().await;
        // Filter by git_root path — the polymorphic filter must match this
        let filter = SearchPrefilter {
            projects: vec!["/dev/proj-a".to_string()],
            ..Default::default()
        };
        let ids = db.search_prefilter_session_ids(&filter).await.unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains("s1"));
        assert!(ids.contains("s2"));
    }

    #[tokio::test]
    async fn test_prefilter_by_project_uses_project_id() {
        let db = setup_db().await;
        // Filter by project_id (encoded form) — should also match
        let filter = SearchPrefilter {
            projects: vec!["proj-b".to_string()],
            ..Default::default()
        };
        let ids = db.search_prefilter_session_ids(&filter).await.unwrap();
        assert_eq!(ids.len(), 1);
        assert!(ids.contains("s3"));
    }

    #[tokio::test]
    async fn test_prefilter_by_branch() {
        let db = setup_db().await;
        let filter = SearchPrefilter {
            branches: vec!["main".to_string()],
            ..Default::default()
        };
        let ids = db.search_prefilter_session_ids(&filter).await.unwrap();
        // s1 (proj-a/main) and s3 (proj-b/main)
        assert_eq!(ids.len(), 2);
        assert!(ids.contains("s1"));
        assert!(ids.contains("s3"));
    }

    #[tokio::test]
    async fn test_prefilter_by_model() {
        let db = setup_db().await;
        let filter = SearchPrefilter {
            models: vec!["claude-3-5-sonnet-20241022".to_string()],
            ..Default::default()
        };
        let ids = db.search_prefilter_session_ids(&filter).await.unwrap();
        assert_eq!(ids.len(), 1);
        assert!(ids.contains("s2"));
    }

    #[tokio::test]
    async fn test_prefilter_by_project_and_branch() {
        let db = setup_db().await;
        let filter = SearchPrefilter {
            projects: vec!["/dev/proj-a".to_string()],
            branches: vec!["main".to_string()],
            ..Default::default()
        };
        let ids = db.search_prefilter_session_ids(&filter).await.unwrap();
        assert_eq!(ids.len(), 1);
        assert!(ids.contains("s1"));
    }

    #[tokio::test]
    async fn test_prefilter_by_date_range_after() {
        let db = setup_db().await;
        // last_message_at >= 1710000150 → s2 (200) and s3 (300)
        let filter = SearchPrefilter {
            after: Some(1710000150),
            ..Default::default()
        };
        let ids = db.search_prefilter_session_ids(&filter).await.unwrap();
        assert_eq!(ids.len(), 2);
        assert!(ids.contains("s2"));
        assert!(ids.contains("s3"));
    }

    #[tokio::test]
    async fn test_prefilter_by_date_range_before() {
        let db = setup_db().await;
        // last_message_at <= 1710000199 → s1 (100) only
        let filter = SearchPrefilter {
            before: Some(1710000199),
            ..Default::default()
        };
        let ids = db.search_prefilter_session_ids(&filter).await.unwrap();
        assert_eq!(ids.len(), 1);
        assert!(ids.contains("s1"));
    }

    #[tokio::test]
    async fn test_prefilter_by_date_range_combined() {
        let db = setup_db().await;
        // 1710000101 <= last_message_at <= 1710000299 → s2 (200) only
        let filter = SearchPrefilter {
            after: Some(1710000101),
            before: Some(1710000299),
            ..Default::default()
        };
        let ids = db.search_prefilter_session_ids(&filter).await.unwrap();
        assert_eq!(ids.len(), 1);
        assert!(ids.contains("s2"));
    }

    #[tokio::test]
    async fn test_prefilter_is_empty() {
        assert!(SearchPrefilter::default().is_empty());
        assert!(!SearchPrefilter {
            projects: vec!["x".to_string()],
            ..Default::default()
        }
        .is_empty());
        assert!(!SearchPrefilter {
            branches: vec!["main".to_string()],
            ..Default::default()
        }
        .is_empty());
        assert!(!SearchPrefilter {
            models: vec!["opus".to_string()],
            ..Default::default()
        }
        .is_empty());
        assert!(!SearchPrefilter {
            after: Some(1000),
            ..Default::default()
        }
        .is_empty());
        assert!(!SearchPrefilter {
            before: Some(2000),
            ..Default::default()
        }
        .is_empty());
    }
}
