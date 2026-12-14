use chrono::Utc;
use rusqlite::{
    params, Connection, OpenFlags, OptionalExtension, Row, Transaction, TransactionBehavior,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;
use tree_ring_memory_core::{
    maintenance::plan_lifecycle, pruning::plan_pruning, TreeRingError, TreeRingResult,
};

use crate::{
    find_consolidation_on_connection, insert_consolidation_record, policy, schema, search,
    sqlite_error_from_rusqlite, write, PolicyMode, SQLiteMemoryStore, StoredConsolidation,
    WriteContext, SQLITE_SCHEMA_VERSION,
};

pub(crate) fn count_query(connection: &Connection, sql: &str) -> TreeRingResult<usize> {
    let count: i64 = connection
        .query_row(sql, [], |row| row.get(0))
        .map_err(sqlite_error_from_rusqlite)?;
    Ok(count as usize)
}

pub(crate) fn rebuild_fts_in_transaction(transaction: &Transaction<'_>) -> TreeRingResult<()> {
    let events = {
        let mut statement = transaction
            .prepare("SELECT raw_json FROM memories ORDER BY created_at DESC")
            .map_err(sqlite_error_from_rusqlite)?;
        let rows = statement
            .query_map([], search::event_from_row)
            .map_err(sqlite_error_from_rusqlite)?;
        search::collect_rows(rows)?
    };
    transaction
        .execute("DELETE FROM memory_fts", [])
        .map_err(sqlite_error_from_rusqlite)?;
    let mut insert_fts = transaction
        .prepare("INSERT INTO memory_fts (id, summary, details, tags, source_ref) VALUES (?, ?, ?, ?, ?)")
        .map_err(sqlite_error_from_rusqlite)?;
    for event in events {
        insert_fts
            .execute(params![
                &event.id,
                &event.summary,
                &event.details,
                event.tags.join(" "),
                &event.source.ref_,
            ])
            .map_err(sqlite_error_from_rusqlite)?;
    }
    Ok(())
}

pub(crate) fn stored_consolidation_from_row(
    row: &Row<'_>,
) -> rusqlite::Result<TreeRingResult<StoredConsolidation>> {
    let id: String = row.get(0)?;
    let created_at: String = row.get(1)?;
    let output_ids_json: String = row.get(2)?;
    Ok(serde_json::from_str::<Vec<String>>(&output_ids_json)
        .map(|output_memory_ids| StoredConsolidation {
            id,
            created_at,
            output_memory_ids,
        })
        .map_err(Into::into))
}

/// Only counts cross the host boundary, never memory text or identity fields.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct LifecycleReport {
    pub status: String,
    pub day: String,
    pub outer: usize,
    pub inner: usize,
    pub summaries: usize,
    pub deleted: usize,
    #[serde(default)]
    pub pruned: usize,
    #[serde(default)]
    pub neural_comparisons: usize,
    #[serde(default)]
    pub sparse_comparisons: usize,
}

// Derived startup index only. Any writer (including an older CLI) changing
// either endpoint invalidates the pair. No new memory state or export format.
fn refresh_pruning(tx: &Transaction<'_>, pairs: &[(String, String)]) -> TreeRingResult<()> {
    if pairs.is_empty() {
        return Ok(());
    }
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS recall_pruning (
            member TEXT PRIMARY KEY, keeper TEXT NOT NULL CHECK(member <> keeper)
         );
         CREATE INDEX IF NOT EXISTS pruning_keeper ON recall_pruning(keeper);
         CREATE TRIGGER IF NOT EXISTS pruning_update AFTER UPDATE ON memories BEGIN
            DELETE FROM recall_pruning WHERE member=OLD.id OR keeper=OLD.id;
         END;
         CREATE TRIGGER IF NOT EXISTS pruning_delete AFTER DELETE ON memories BEGIN
            DELETE FROM recall_pruning WHERE member=OLD.id OR keeper=OLD.id;
         END;",
    )
    .map_err(sqlite_error_from_rusqlite)?;
    let mut insert = tx
        .prepare("INSERT OR REPLACE INTO recall_pruning(member, keeper) VALUES (?, ?)")
        .map_err(sqlite_error_from_rusqlite)?;
    for (member, keeper) in pairs {
        insert
            .execute(params![member, keeper])
            .map_err(sqlite_error_from_rusqlite)?;
    }
    Ok(())
}

enum Schedule<'a> {
    Daily { agent: Option<&'a str> },
    Preview,
    Apply,
}

const PARTITION: &str = "(?1 OR project IS ?2)
    AND (?3 OR (scope='agent' AND agent_profile=?4)
        OR (?4 IS NULL AND scope IN ('global','project','manual')))";

pub(crate) fn has_pruning(connection: &Connection) -> TreeRingResult<bool> {
    connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='recall_pruning')",
        [], |row| row.get(0),
    ).map_err(sqlite_error_from_rusqlite)
}

impl SQLiteMemoryStore {
    /// Open an existing v3 store only. Never initialize, migrate, inherit a
    /// capability or wait behind a busy writer during automatic housekeeping.
    pub fn daily_lifecycle(
        path: &Path,
        project: Option<&str>,
        agent: Option<&str>,
    ) -> TreeRingResult<LifecycleReport> {
        let connection = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(sqlite_error_from_rusqlite)?;
        connection
            .busy_timeout(std::time::Duration::from_millis(100))
            .map_err(sqlite_error_from_rusqlite)?;
        schema::register_writer_protocol(&connection)?;
        if schema::user_version(&connection)? != SQLITE_SCHEMA_VERSION {
            return Err(TreeRingError::Validation(
                "lifecycle requires current schema".into(),
            ));
        }
        let mut store = Self {
            connection,
            write_context: WriteContext::anonymous(),
        };
        store.run_lifecycle(project, Schedule::Daily { agent })
    }

    /// Explicit operator pass. Unlike the daily worker this may cover all
    /// partitions, but consolidation always groups by scope and owner.
    pub fn lifecycle(
        &mut self,
        project: Option<&str>,
        apply: bool,
    ) -> TreeRingResult<LifecycleReport> {
        self.run_lifecycle(
            project,
            if apply {
                Schedule::Apply
            } else {
                Schedule::Preview
            },
        )
    }

    fn run_lifecycle(
        &mut self,
        project: Option<&str>,
        schedule: Schedule<'_>,
    ) -> TreeRingResult<LifecycleReport> {
        let apply = !matches!(schedule, Schedule::Preview);
        let behavior = if apply {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        };
        let tx = self
            .connection
            .transaction_with_behavior(behavior)
            .map_err(sqlite_error_from_rusqlite)?;
        let now = Utc::now();
        let day = now.date_naive().to_string();
        let mut report = LifecycleReport {
            day,
            status: if apply { "applied" } else { "preview" }.into(),
            ..Default::default()
        };
        let key = if let Schedule::Daily { agent } = schedule {
            if policy::policy_status_on_connection(&tx)?.mode != PolicyMode::Open {
                report.status = "coordinated".into();
                return Ok(report);
            }
            // A single replaceable success marker per partition, not per session.
            let key = Sha256::digest(serde_json::to_vec(&(project, agent))?);
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS lifecycle_runs (
                partition BLOB PRIMARY KEY, day TEXT NOT NULL, counts TEXT NOT NULL
            )",
            )
            .map_err(sqlite_error_from_rusqlite)?;
            let previous: Option<String> = tx
                .query_row(
                    "SELECT counts FROM lifecycle_runs WHERE partition=? AND day=?",
                    params![key.as_slice(), report.day],
                    |row| row.get(0),
                )
                .optional()
                .map_err(sqlite_error_from_rusqlite)?;
            if let Some(previous) = previous {
                report = serde_json::from_str(&previous)?;
                report.status = "current".into();
                return Ok(report);
            }
            Some(key)
        } else {
            None
        };
        if apply {
            if let policy::AuthorizationOutcome::Denied(error) =
                policy::authorize_coordinator_action(&tx, &self.write_context, "lifecycle", None)?
            {
                tx.commit().map_err(sqlite_error_from_rusqlite)?;
                return Err(error);
            }
        }
        let agent = match schedule {
            Schedule::Daily { agent } => agent,
            _ => None,
        };
        let partition = params![
            key.is_none() && project.is_none(),
            project,
            key.is_none(),
            agent
        ];
        let events = {
            let mut query = tx
                .prepare(&format!(
                    "SELECT raw_json, id, project, scope, agent_profile FROM memories
                 WHERE superseded_by IS NULL AND sensitivity='normal'
                   AND (ring IN ('cambium','outer') OR expires_at IS NOT NULL
                        OR (ring='inner' AND event_type IN ('decision','lesson','preference')))
                   AND NOT EXISTS (SELECT 1 FROM redaction_tombstones WHERE memory_id=memories.id)
                   AND {PARTITION}
                 ORDER BY salience DESC, confidence DESC, created_at DESC, id",
                ))
                .map_err(sqlite_error_from_rusqlite)?;
            let rows = query
                .query_map(partition, |row| {
                    let event = search::event_from_row(row)?;
                    if let Ok(e) = &event {
                        // Do not act on a corrupt payload that points outside the selected partition.
                        if e.id != row.get::<_, String>(1)?
                            || e.project != row.get::<_, Option<String>>(2)?
                            || e.scope != row.get::<_, String>(3)?
                            || e.agent_profile != row.get::<_, Option<String>>(4)?
                        {
                            return Ok(Err(TreeRingError::Validation(
                                "inconsistent lifecycle identity".into(),
                            )));
                        }
                    }
                    Ok(event)
                })
                .map_err(sqlite_error_from_rusqlite)?;
            search::collect_rows(rows)?
        };
        let pruning = plan_pruning(&events);
        report.pruned = pruning.pairs.len();
        report.neural_comparisons = pruning.neural_comparisons;
        report.sparse_comparisons = pruning.sparse_comparisons;
        let pairs: Vec<_> = pruning
            .pairs
            .into_iter()
            .map(|(member, keeper)| (member.to_owned(), keeper.to_owned()))
            .collect();
        let plan = plan_lifecycle(events, now)?;
        for event in &plan.moved {
            if event.ring == "outer" {
                report.outer += 1;
            } else {
                report.inner += 1;
            }
            if apply {
                write::put_in_transaction(&tx, event)?;
            }
        }
        for id in &plan.expired {
            if !apply || write::delete_in_transaction(&tx, id)? {
                report.deleted += 1;
            }
        }
        for mut weekly in plan.weekly {
            let ids = serde_json::to_string(&weekly.source_memory_ids)?;
            if find_consolidation_on_connection(
                &tx,
                weekly.period_type.as_str(),
                &weekly.period_key,
                &ids,
            )?
            .is_some()
            {
                continue;
            }
            report.summaries += weekly.outputs.len();
            if apply {
                for output in &weekly.outputs {
                    write::put_in_transaction(&tx, &output.memory)?;
                }
                weekly.status = "created".into();
                weekly.notes = "Lifecycle weekly consolidation.".into();
                insert_consolidation_record(&tx, &weekly, &ids)?;
            }
        }
        if apply {
            if has_pruning(&tx)? {
                tx.execute(
                    &format!(
                        "DELETE FROM recall_pruning WHERE member IN
                    (SELECT id FROM memories WHERE {PARTITION})"
                    ),
                    partition,
                )
                .map_err(sqlite_error_from_rusqlite)?;
            }
            refresh_pruning(&tx, &pairs)?;
        }
        if let Some(key) = key {
            tx.execute(
                "INSERT OR REPLACE INTO lifecycle_runs (partition, day, counts) VALUES (?, ?, ?)",
                params![key.as_slice(), report.day, serde_json::to_string(&report)?],
            )
            .map_err(sqlite_error_from_rusqlite)?;
        }
        tx.commit().map_err(sqlite_error_from_rusqlite)?;
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tree_ring_memory_core::MemoryEvent;

    fn old_note(agent: &str) -> MemoryEvent {
        let mut e = MemoryEvent::new("Orchard uses green baskets.", "decision").unwrap();
        e.created_at = "2020-02-01T00:00:00Z".into();
        e.scope = "agent".into();
        e.project = Some("orchard".into());
        e.agent_profile = Some(agent.into());
        e
    }

    #[test]
    fn startup_pruning_is_scoped_reversible_and_preserves_search_and_sources() {
        use crate::{MemoryRetriever, SessionRecallScope};
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("memory.sqlite");
        let mut store = SQLiteMemoryStore::open(&path).unwrap();
        let mut leader = old_note("alice");
        leader.summary = "Always run the full test suite before deploying to production.".into();
        leader.salience = 0.9;
        let mut repeat = old_note("alice");
        repeat.summary = leader.summary.replace("full", "complete");
        let mut other = old_note("bob");
        other.summary = leader.summary.clone();
        let mut conflict = old_note("alice");
        conflict.summary = leader.summary.replace("before", "after");
        store
            .put_many(&[leader.clone(), repeat.clone(), other, conflict.clone()])
            .unwrap();
        let brief = |store: &SQLiteMemoryStore, query| {
            MemoryRetriever::new(store)
                .recall_for_session_timeout(
                    query,
                    &SessionRecallScope {
                        project: "orchard",
                        project_alias: None,
                        agent_profile: "alice",
                        workflow_id: "new",
                        session_id: "new",
                    },
                    8,
                    std::time::Duration::from_secs(5),
                )
                .unwrap()
                .into_iter()
                .map(|r| r.memory.id)
                .collect::<Vec<_>>()
        };
        let mut ro = SQLiteMemoryStore::open_read_only(&path).unwrap();
        assert_eq!(ro.lifecycle(None, false).unwrap().pruned, 1);
        assert!(!has_pruning(&ro.connection).unwrap());
        assert_eq!(brief(&ro, None), [leader.id.clone(), conflict.id.clone()]);
        let pass =
            SQLiteMemoryStore::daily_lifecycle(&path, Some("orchard"), Some("alice")).unwrap();
        assert_eq!(pass.pruned, 1);
        assert_eq!(pass.neural_comparisons + pass.sparse_comparisons, 1);
        let count = || count_query(&ro.connection, "SELECT count(*) FROM recall_pruning").unwrap();
        assert_eq!(count(), 1);
        assert_eq!(brief(&ro, None), [leader.id.clone(), conflict.id]);
        assert_eq!(brief(&ro, Some("complete")), [repeat.id.clone()]);
        assert_eq!(ro.get(&repeat.id).unwrap().unwrap().summary, repeat.summary);
        leader.summary = "Use a separate queue for release builds.".into();
        store.put(&leader).unwrap();
        assert_eq!(count(), 0);
        assert_eq!(brief(&ro, None).len(), 3);
        leader.summary = repeat.summary.clone();
        store.put(&leader).unwrap();
        assert_eq!(store.lifecycle(None, true).unwrap().pruned, 1);
        store.delete(&leader.id).unwrap();
        assert_eq!(count(), 0);
        assert!(brief(&ro, None).contains(&repeat.id));
    }

    #[test]
    fn daily_pass_is_scoped_atomic_and_retry_safe() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("memory.sqlite");
        let daily = || SQLiteMemoryStore::daily_lifecycle(&path, Some("orchard"), Some("alice"));
        assert!(daily().is_err() && !path.exists());
        let mut store = SQLiteMemoryStore::open(&path).unwrap();
        let old = old_note("alice");
        let mut temporary = old_note("alice");
        temporary.retention = "ephemeral".into();
        temporary.expires_at = Some("2021-01-01T00:00:00Z".into());
        let mut protected = vec![old_note("bob"), old_note("alice")];
        protected[1].project = Some("another".into());
        for ring in ["scar", "heartwood", "seed"] {
            let mut e = temporary.clone();
            e.id = format!("keep_{ring}");
            e.ring = ring.into();
            protected.push(e);
        }
        store.put_many(&protected).unwrap();
        store.put(&old).unwrap();
        store.put(&temporary).unwrap();
        let mut ro = SQLiteMemoryStore::open_read_only(&path).unwrap();
        let preview = ro.lifecycle(Some("orchard"), false).unwrap();
        assert_eq!((preview.inner, preview.deleted), (2, 1));
        store.connection.execute_batch("CREATE TRIGGER fail_index BEFORE INSERT ON consolidations BEGIN SELECT RAISE(ABORT, 'retry'); END;").unwrap();
        assert!(daily().is_err());
        assert_eq!(store.get(&old.id).unwrap(), Some(old.clone()));
        assert!(store.get(&temporary.id).unwrap().is_some());
        store
            .connection
            .execute_batch("DROP TRIGGER fail_index")
            .unwrap();
        let report = daily().unwrap();
        assert_eq!((report.inner, report.summaries, report.deleted), (1, 1, 1));
        assert_eq!(daily().unwrap().status, "current");
        assert!(store.get(&temporary.id).unwrap().is_none());
        assert_eq!(store.get(&old.id).unwrap().unwrap().ring, "inner");
        for note in protected {
            assert_eq!(store.get(&note.id).unwrap(), Some(note));
        }
        assert_eq!(
            count_query(&store.connection, "SELECT count(*) FROM consolidations").unwrap(),
            1
        );
        assert_eq!(
            count_query(&store.connection, "SELECT count(*) FROM memory_fts").unwrap(),
            store.list_all(true).unwrap().len()
        );
        store.enable_coordinated_policy(None).unwrap();
        assert_eq!(daily().unwrap().status, "coordinated");
        assert!(store.lifecycle(None, true).is_err());
        assert_eq!(ro.lifecycle(None, false).unwrap().inner, 2);
    }
}
