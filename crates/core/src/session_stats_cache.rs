//! Session stats kept in memory, so an unchanged file is parsed only once.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::SystemTime;

use crate::session_catalog::{CatalogRow, Filter, SessionCatalog, Sort};
use crate::session_stats::{extract_stats, SessionStats};

/// A parsed transcript can take several times its file size in memory, so
/// this bounds how many are held at once.
const MAX_THREADS: usize = 8;

/// Stats of session files, keyed by path.
#[derive(Default)]
pub struct SessionStatsCache {
    entries: Mutex<HashMap<PathBuf, Entry>>,
}

/// Stats of a file as it was at one size and modification time.
struct Entry {
    size: u64,
    modified: SystemTime,
    stats: Arc<SessionStats>,
}

impl SessionStatsCache {
    /// Stats of each row's file, in the order of `rows`; `None` for a file
    /// that cannot be read.
    ///
    /// Parses new and changed files in parallel and blocks until all are done.
    /// A second caller waits, so two requests never parse the same file twice.
    pub fn read(&self, rows: &[CatalogRow]) -> Vec<Option<Arc<SessionStats>>> {
        let mut entries = self.entries.lock().unwrap();
        let known = &*entries;
        let next = AtomicUsize::new(0);
        let worker = || {
            let mut found = Vec::new();
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                let Some(row) = rows.get(index) else {
                    return found;
                };
                if let Ok(entry) = read_entry(row, known.get(&row.file_path)) {
                    found.push((index, entry));
                }
            }
        };
        let threads = thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MAX_THREADS)
            .min(rows.len());
        let found: Vec<(usize, Entry)> = thread::scope(|scope| {
            let handles: Vec<_> = (0..threads).map(|_| scope.spawn(worker)).collect();
            handles
                .into_iter()
                .flat_map(|handle| handle.join().expect("session file reader panicked"))
                .collect()
        });

        let mut stats = vec![None; rows.len()];
        for (index, entry) in found {
            stats[index] = Some(Arc::clone(&entry.stats));
            entries.insert(rows[index].file_path.clone(), entry);
        }
        stats
    }

    /// Forget the files that are no longer in `catalog`.
    pub fn drop_unlisted(&self, catalog: &SessionCatalog) {
        let everything = Filter::default();
        let mut rows = catalog.list(&everything, Sort::LastTsDesc, usize::MAX);
        rows.extend(catalog.list_archived(&everything));
        let listed: HashSet<PathBuf> = rows.into_iter().map(|row| row.file_path).collect();
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|path, _| listed.contains(path));
    }
}

/// Reuse `known` when the row's file has not changed since, else parse the file.
fn read_entry(row: &CatalogRow, known: Option<&Entry>) -> std::io::Result<Entry> {
    // Read before the parse: a line appended meanwhile then counts as a change.
    let metadata = std::fs::metadata(&row.file_path)?;
    let (size, modified) = (metadata.len(), metadata.modified()?);
    let stats = match known {
        Some(entry) if (entry.size, entry.modified) == (size, modified) => Arc::clone(&entry.stats),
        _ => Arc::new(extract_stats(&row.file_path, row.is_compressed)?),
    };
    Ok(Entry {
        size,
        modified,
        stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn unchanged_file_is_not_parsed_again() {
        const PROMPT: &str = r#"{"type":"user","message":{"role":"user","content":"hello"}}"#;
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let mut file = std::fs::File::create(project.join("session.jsonl")).unwrap();
        writeln!(file, "{PROMPT}").unwrap();
        let catalog = SessionCatalog::new();
        catalog
            .rebuild_from_filesystem(root.path(), &root.path().join("no-backup"))
            .unwrap();
        let rows = catalog.list(&Filter::default(), Sort::LastTsDesc, 1);
        let cache = SessionStatsCache::default();
        let read = || cache.read(&rows).remove(0).unwrap();

        let first = read();
        assert_eq!(first.user_prompt_count, 1);
        assert!(Arc::ptr_eq(&first, &read()), "the file was parsed again");

        writeln!(file, "{PROMPT}").unwrap();
        assert_eq!(read().user_prompt_count, 2);
    }
}
