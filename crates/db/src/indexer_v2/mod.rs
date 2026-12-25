//! Live updates of `session_stats`: watches the transcripts and asks
//! `indexer_parallel`, the only writer of transcript data, to read a changed
//! session again.
//!
//! | Sub-module      | Purpose                                              |
//! |-----------------|------------------------------------------------------|
//! | `config`        | `StatsDelta` payload of the Stage C rollups          |
//! | `orchestrator`  | `spawn_shadow_indexer`                               |
//! | `watcher`       | `start_watcher` (fsnotify, parent transcripts only)  |
//! | `drift`         | `compare_session`                                    |

mod config;
mod drift;
mod orchestrator;
mod watcher;

pub use config::{DeltaSource, StatsDelta};
pub use drift::{compare_session, DriftReport, FieldDiff};
pub use orchestrator::{
    default_projects_dir, default_projects_dirs, spawn_shadow_indexer,
    spawn_shadow_indexer_with_root, spawn_shadow_indexer_with_roots,
};
pub use watcher::{start_watcher, FileEvent, FILE_EVENT_CHANNEL_CAPACITY};
