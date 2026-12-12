use tree_ring_memory_core::MemoryEvent;
use tree_ring_memory_sqlite::SQLiteMemoryStore;

use super::model::DashboardStats;

#[derive(Debug, Clone)]
pub struct StoreSnapshot {
    pub memories: Vec<MemoryEvent>,
    pub dashboard: DashboardStats,
}

pub struct StoreWatcher {
    previous: Option<DashboardStats>,
    stamp: Option<(i64, u64)>,
    expires: Option<chrono::DateTime<chrono::Utc>>,
}

impl StoreWatcher {
    pub fn new() -> Self {
        Self {
            previous: None,
            stamp: None,
            expires: None,
        }
    }

    pub fn needs_refresh(&self, store: &SQLiteMemoryStore) -> Result<bool, String> {
        Ok(self.expires.is_some_and(|time| time <= chrono::Utc::now())
            || self.stamp != Some(store.change_stamp().map_err(|err| err.to_string())?))
    }

    pub fn refresh(
        &mut self,
        store: &SQLiteMemoryStore,
        history: bool,
        sensitive: bool,
    ) -> Result<StoreSnapshot, String> {
        // Sample before reading so a concurrent commit cannot be missed.
        let stamp = store.change_stamp().map_err(|err| err.to_string())?;
        let rows = store.review_rows().map_err(|err| err.to_string())?;
        let dashboard =
            DashboardStats::from_memories(rows.iter().map(|(m, _)| m), self.previous.as_ref());
        self.expires = rows
            .iter()
            .filter(|(_, current)| *current)
            .filter_map(|(memory, _)| {
                memory
                    .expires_at
                    .as_ref()?
                    .parse::<chrono::DateTime<chrono::Utc>>()
                    .ok()
            })
            .min();
        let memories = rows
            .into_iter()
            .filter_map(|(memory, current)| {
                ((history || current) && (sensitive || memory.sensitivity == "normal"))
                    .then_some(memory)
            })
            .collect();
        self.stamp = Some(stamp);
        self.previous = Some(dashboard.clone());
        Ok(StoreSnapshot {
            memories,
            dashboard,
        })
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;
    use tree_ring_memory_core::MemoryEvent;

    use super::*;

    #[test]
    fn store_refresh_derives_current_counts() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let event = MemoryEvent::new("Use store watch", "lesson").unwrap();
        store.put(&event).unwrap();
        let mut watcher = StoreWatcher::new();

        let snapshot = watcher.refresh(&store, false, false).unwrap();

        assert_eq!(snapshot.dashboard.total, 1);
        assert_eq!(snapshot.memories.len(), 1);
        assert!(!watcher.needs_refresh(&store).unwrap());
        let mut writer = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut expired = MemoryEvent::new("Expired guidance", "lesson").unwrap();
        expired.expires_at = Some("2000-01-01T00:00:00Z".into());
        writer.put(&expired).unwrap();
        assert!(watcher.needs_refresh(&store).unwrap());
        let live = watcher.refresh(&store, false, false).unwrap();
        assert_eq!(live.dashboard.total, 2);
        assert_eq!(live.memories.len(), 1);
        assert_eq!(
            watcher.refresh(&store, true, false).unwrap().memories.len(),
            2
        );
        store
            .put(&MemoryEvent::new("Local edit", "lesson").unwrap())
            .unwrap();
        assert!(watcher.needs_refresh(&store).unwrap());
    }
}
