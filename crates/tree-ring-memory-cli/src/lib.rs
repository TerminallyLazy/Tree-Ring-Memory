pub mod activation;
pub mod workflow_proof;

/// Opportunistic maintenance never changes the outcome of a committed write or recall.
pub fn maintain_on_activity(path: &std::path::Path, project: Option<&str>, agent: Option<&str>) {
    if std::env::var_os("TREE_RING_AUTO_MAINTAIN").as_deref() == Some(std::ffi::OsStr::new("0")) {
        return;
    }
    if tree_ring_memory_sqlite::SQLiteMemoryStore::daily_lifecycle(path, project, agent).is_err() {
        eprintln!("Tree Ring maintenance deferred; check tree-ring lifecycle and store access.");
    }
}
