//! `StatsDelta`: one session's stats as the Stage C rollup writer takes them.

use claude_view_session_parser::SessionStats;

/// Origin of a [`StatsDelta`].
///
/// Carried through the writer path so the Phase 4 Stage C consumer and
/// the `/metrics` endpoint can label drop counters and coalesce
/// decisions per producer. Phase 2.5 reads the label off
/// `stage_c_producer_drop_total`; later phases consume `old`/`new` for
/// rollup deltas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeltaSource {
    /// Indexer_v2 fsnotify shadow indexer.
    Indexer,
    /// Live-session tail parser (`server/live/manager/watcher.rs`).
    LiveTail,
    /// Drift healer — Phase 7 reconciliation after drift detector fires.
    DriftHealer,
}

impl DeltaSource {
    /// Label used for the `stage_c_producer_drop_total{producer}` metric
    /// and any other per-producer observability surface.
    pub const fn metric_label(self) -> &'static str {
        match self {
            DeltaSource::Indexer => "indexer",
            DeltaSource::LiveTail => "live_tail",
            DeltaSource::DriftHealer => "drift_healer",
        }
    }
}

/// One session's stats, applied to the rollup tables by
/// [`crate::stage_c::apply_stats_delta`].
#[derive(Debug, Clone)]
pub struct StatsDelta {
    /// Session UUID — matches `session_stats.session_id`.
    pub session_id: String,
    /// blake3 head+tail of the source JSONL bytes at parse time.
    pub source_content_hash: Vec<u8>,
    /// Byte length of the source JSONL at parse time.
    pub source_size: i64,
    /// Filesystem inode at parse time (None on platforms without inodes).
    pub source_inode: Option<i64>,
    /// blake3 of the file's mid 64 KB (only computed for files >1 MiB).
    pub source_mid_hash: Option<Vec<u8>>,

    // ── Phase 3 PR 3.a filesystem-mirror fields ──
    //
    // These answer "which project owns this session?", "where is the
    // JSONL on disk?" and "live vs. archived?" for the read-side adapter
    // (`SessionCatalogAdapter`) without touching a second source. Phase
    // 3 readers are DB-only; these columns let the adapter serve them.
    //
    /// Project directory name (`~/.claude/projects/<project_id>/...`).
    /// Derived from the parent directory of the JSONL file at parse time.
    pub project_id: String,
    /// Absolute path to the JSONL file on disk (live `.jsonl` or backup
    /// `.jsonl.gz`). Stored for per-session reads that still need to
    /// re-parse the raw JSONL (e.g. full message history).
    pub source_file_path: String,
    /// `true` if the file is a backup-archive `.jsonl.gz`, `false` for
    /// a live `.jsonl`. The writer persists `1`/`0` (SQLite STRICT has
    /// no BOOLEAN).
    pub is_compressed: bool,
    /// Filesystem mtime at parse time (unix seconds). Secondary sort key
    /// for rows where `last_message_at` is NULL.
    pub source_mtime: i64,

    /// Parsed + extracted statistics that populate the 24 stats columns.
    /// Matches the Phase 2.5 design's `new: SessionStats` — the writer
    /// persists this.
    pub stats: SessionStats,

    // ── Phase 2.5 lineage (reserved for Phase 4 Stage C rollups) ──
    /// Previous `SessionStats` for this session, if the producer can
    /// compute it cheaply. `None` on first observation (indexer cold
    /// start) or when the producer opts out. Not consumed in Phase 2.5;
    /// Phase 4 Stage C uses it for rollup delta emission.
    pub old: Option<SessionStats>,
    /// Monotonic sequence number per producer. Phase 2.5 consumers only
    /// log this; Phase 4 Stage C uses it for ordering + coalesce dedup.
    pub seq: u64,
    /// Producer identity — drives labeled drop metrics and per-producer
    /// observability.
    pub source: DeltaSource,
}

#[cfg(test)]
mod tests {
    use super::DeltaSource;

    /// The `stage_c_producer_drop_total{producer=…}` labels are a public
    /// contract: the Prometheus scraper + dashboards key off these
    /// strings. Renaming a variant's label silently breaks alerts, so
    /// we pin the mapping here.
    #[test]
    fn delta_source_metric_labels_are_the_sota_contract() {
        assert_eq!(DeltaSource::Indexer.metric_label(), "indexer");
        assert_eq!(DeltaSource::LiveTail.metric_label(), "live_tail");
        assert_eq!(DeltaSource::DriftHealer.metric_label(), "drift_healer");
    }
}
