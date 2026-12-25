// crates/db/src/indexer_parallel/pipeline/pruning.rs
// Forget the indexing state of JSONL files that no longer exist on disk.

use std::path::Path;

use crate::Database;

/// Remove the `indexer_state` rows whose JSONL file no longer exists on disk.
/// The session itself stays: its statistics outlive the transcript.
pub async fn prune_indexer_state(db: &Database) -> Result<u64, String> {
    let missing: Vec<String> = db
        .get_all_indexer_states()
        .await
        .map_err(|e| format!("Failed to query indexer state: {}", e))?
        .into_keys()
        .filter(|path| !Path::new(path).exists())
        .collect();

    db.remove_indexer_states(&missing)
        .await
        .map_err(|e| format!("Failed to prune indexer state: {}", e))
}
