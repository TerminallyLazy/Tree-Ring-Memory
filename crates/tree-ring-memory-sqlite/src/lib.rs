use rusqlite::{
    params, params_from_iter, types::Value, Connection, ErrorCode, OptionalExtension,
    TransactionBehavior,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tree_ring_memory_core::models::{sqlite_error, MemoryEvent, TreeRingError, TreeRingResult};
use tree_ring_memory_core::recall::{search_queries, RecallScorer};
use tree_ring_memory_core::{
    audit_memories, consolidate_memories, decode_jsonl, encode_jsonl, normalize_import_events,
    normalize_legacy_private_scope_identity, plan_maintenance, AuditReport, ConsolidationReport,
    ConsolidationRequest, MaintenanceActionType, MaintenanceFtsReport, MaintenanceReport,
    MaintenanceRequest, SensitivityGuard,
};

mod lifecycle;
mod policy;
mod schema;
mod search;
mod session_recall;
mod write;

pub use lifecycle::LifecycleReport;
pub use policy::{AuthorizationAuditEvent, PolicyGrant, PolicyMode, PolicyStatus, WriteContext};
pub use session_recall::SessionRecallScope;

const SQLITE_SCHEMA_VERSION: i64 = 3;

#[derive(Debug, Clone)]
pub struct RecallResult {
    pub memory: MemoryEvent,
    pub score: f64,
    pub ranking: std::collections::BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Copy)]
pub struct RecallOptions<'a> {
    pub project: Option<&'a str>,
    pub agent_profile: Option<&'a str>,
    pub workflow_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub scope: Option<&'a str>,
    pub rings: Option<&'a [String]>,
    pub event_types: Option<&'a [String]>,
    pub include_sensitive: bool,
    pub include_superseded: bool,
    pub limit: usize,
    pub explain_ranking: bool,
}

impl Default for RecallOptions<'_> {
    fn default() -> Self {
        Self {
            project: None,
            agent_profile: None,
            workflow_id: None,
            session_id: None,
            scope: None,
            rings: None,
            event_types: None,
            include_sensitive: false,
            include_superseded: false,
            limit: 8,
            explain_ranking: false,
        }
    }
}

/// Payload-free diagnostics about routing, not a proof of model behavior.
#[derive(Debug, Default)]
pub struct StoreHealth {
    pub live: usize,
    pub matched_project: usize,
    pub missing_project: usize,
    pub placeholder_project: usize,
    pub captures: usize,
    pub latest_capture_unix: Option<i64>,
}

pub struct SQLiteMemoryStore {
    connection: Connection,
    write_context: WriteContext,
}

#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum PutOutcome {
    Created,
    Existing(MemoryEvent),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StoredConsolidation {
    id: String,
    created_at: String,
    output_memory_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub memory_count: usize,
    pub sensitive_included: bool,
    pub superseded_included: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportReport {
    pub valid_count: usize,
    pub inserted_count: usize,
    pub replaced_count: usize,
    pub skipped_duplicate_count: usize,
    pub dry_run: bool,
}

impl SQLiteMemoryStore {
    pub fn open(path: impl AsRef<Path>) -> TreeRingResult<Self> {
        Self::open_with_context(path, WriteContext::anonymous())
    }

    pub fn open_with_context(
        path: impl AsRef<Path>,
        context: WriteContext,
    ) -> TreeRingResult<Self> {
        let connection = schema::open_connection(path.as_ref())?;
        let store = Self {
            connection,
            write_context: context,
        };
        store.migrate()?;
        Ok(store)
    }

    pub fn open_read_only(path: impl AsRef<Path>) -> TreeRingResult<Self> {
        let connection = schema::open_read_only_connection(path.as_ref())?;
        Ok(Self {
            connection,
            write_context: WriteContext::anonymous(),
        })
    }

    /// Returns the filesystem path SQLite reports for the main database.
    /// In-memory and otherwise pathless databases fail closed for callers that
    /// must bind behavior to one configured local store.
    pub fn database_path(&self) -> TreeRingResult<PathBuf> {
        let path: String = self
            .connection
            .query_row("PRAGMA database_list", [], |row| row.get(2))
            .map_err(sqlite_error_from_rusqlite)?;
        if path.is_empty() {
            return Err(TreeRingError::Validation(
                "main SQLite database has no filesystem path".to_string(),
            ));
        }
        Ok(PathBuf::from(path))
    }

    #[cfg(test)]
    pub fn connection_for_testing(&self) -> &Connection {
        &self.connection
    }

    pub fn migrate(&self) -> TreeRingResult<()> {
        if schema::ensure_supported_schema_version(&self.connection)? == SQLITE_SCHEMA_VERSION {
            return Ok(());
        }
        write::retry_locked(|| {
            let transaction = rusqlite::Transaction::new_unchecked(
                &self.connection,
                TransactionBehavior::Immediate,
            )
            .map_err(sqlite_error_from_rusqlite)?;
            if schema::ensure_supported_schema_version(&transaction)? == SQLITE_SCHEMA_VERSION {
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                return Ok(());
            }
            transaction
                .execute_batch(
                    r#"
                CREATE TABLE IF NOT EXISTS memories (
                  id TEXT PRIMARY KEY,
                  created_at TEXT NOT NULL,
                  updated_at TEXT NOT NULL,
                  project TEXT,
                  agent_profile TEXT,
                  workflow_id TEXT,
                  session_id TEXT,
                  operation_id TEXT,
                  scope TEXT NOT NULL,
                  ring TEXT NOT NULL,
                  event_type TEXT NOT NULL,
                  summary TEXT NOT NULL,
                  details TEXT NOT NULL,
                  source_json TEXT NOT NULL,
                  tags_json TEXT NOT NULL,
                  salience REAL NOT NULL,
                  confidence REAL NOT NULL,
                  sensitivity TEXT NOT NULL,
                  retention TEXT NOT NULL,
                  expires_at TEXT,
                  supersedes_json TEXT NOT NULL,
                  superseded_by TEXT,
                  links_json TEXT NOT NULL,
                  review_json TEXT NOT NULL,
                  raw_json TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS operation_claims (
                  namespace_hash BLOB PRIMARY KEY NOT NULL
                    CHECK(length(namespace_hash) = 32),
                  memory_id TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS redaction_tombstones (
                  memory_id TEXT PRIMARY KEY NOT NULL
                );
                CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(
                  id UNINDEXED,
                  summary,
                  details,
                  tags,
                  source_ref
                );
                CREATE TABLE IF NOT EXISTS consolidations (
                  id TEXT PRIMARY KEY,
                  created_at TEXT NOT NULL,
                  period_type TEXT NOT NULL,
                  period_key TEXT NOT NULL,
                  source_memory_ids_json TEXT NOT NULL,
                  output_memory_ids_json TEXT NOT NULL,
                  status TEXT NOT NULL,
                  notes TEXT NOT NULL
                );
                "#,
                )
                .map_err(sqlite_error_from_rusqlite)?;
            policy::create_policy_schema(&transaction)?;
            for (column, definition) in [
                ("workflow_id", "TEXT"),
                ("session_id", "TEXT"),
                ("operation_id", "TEXT"),
            ] {
                if !schema::memory_column_exists(&transaction, column)? {
                    transaction
                        .execute(
                            &format!("ALTER TABLE memories ADD COLUMN {column} {definition}"),
                            [],
                        )
                        .map_err(sqlite_error_from_rusqlite)?;
                }
            }
            normalize_legacy_private_scope_rows(&transaction)?;
            let migration_sql = format!(
                r#"
                CREATE INDEX IF NOT EXISTS idx_memories_project
                  ON memories(project);
                CREATE INDEX IF NOT EXISTS idx_memories_agent_profile
                  ON memories(agent_profile);
                CREATE INDEX IF NOT EXISTS idx_memories_workflow_id
                  ON memories(workflow_id);
                CREATE INDEX IF NOT EXISTS idx_memories_session_id
                  ON memories(session_id);
                CREATE UNIQUE INDEX IF NOT EXISTS idx_memories_operation_namespace
                  ON memories(
                    COALESCE(project, ''),
                    COALESCE(workflow_id, ''),
                    COALESCE(agent_profile, ''),
                    operation_id
                  )
                  WHERE operation_id IS NOT NULL;
                CREATE INDEX IF NOT EXISTS idx_operation_claims_memory_id
                  ON operation_claims(memory_id);
                INSERT OR IGNORE INTO redaction_tombstones (memory_id)
                  SELECT id
                  FROM memories
                  WHERE summary = '[REDACTED]';
                CREATE TRIGGER IF NOT EXISTS memories_writer_protocol_insert
                BEFORE INSERT ON memories
                WHEN tree_ring_writer_protocol() != {writer_protocol_version}
                BEGIN
                  SELECT RAISE(
                    ABORT,
                    'Tree Ring writer protocol {writer_protocol_version} required'
                  );
                END;
                CREATE TRIGGER IF NOT EXISTS memories_writer_protocol_update
                BEFORE UPDATE ON memories
                WHEN tree_ring_writer_protocol() != {writer_protocol_version}
                BEGIN
                  SELECT RAISE(
                    ABORT,
                    'Tree Ring writer protocol {writer_protocol_version} required'
                  );
                END;
                CREATE TRIGGER IF NOT EXISTS memories_writer_protocol_delete
                BEFORE DELETE ON memories
                WHEN tree_ring_writer_protocol() != {writer_protocol_version}
                BEGIN
                  SELECT RAISE(
                    ABORT,
                    'Tree Ring writer protocol {writer_protocol_version} required'
                  );
                END;
                "#,
                writer_protocol_version = schema::WRITER_PROTOCOL_VERSION,
            );
            transaction
                .execute_batch(&migration_sql)
                .map_err(sqlite_error_from_rusqlite)?;
            transaction
                .pragma_update(None, "user_version", SQLITE_SCHEMA_VERSION)
                .map_err(sqlite_error_from_rusqlite)?;
            transaction.commit().map_err(sqlite_error_from_rusqlite)?;
            Ok(())
        })
    }

    pub fn enable_coordinated_policy(
        &mut self,
        label: Option<&str>,
    ) -> TreeRingResult<PolicyGrant> {
        let write_context = self.write_context.clone();
        write::retry_locked(|| {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_error_from_rusqlite)?;
            match policy::enable_policy(&transaction, &write_context, label)? {
                Ok(grant) => {
                    transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                    Ok(grant)
                }
                Err(error) => {
                    transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                    Err(error)
                }
            }
        })
    }

    pub fn rotate_coordinator_capability(
        &mut self,
        label: Option<&str>,
    ) -> TreeRingResult<PolicyGrant> {
        let write_context = self.write_context.clone();
        write::retry_locked(|| {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_error_from_rusqlite)?;
            match policy::rotate_policy_capability(&transaction, &write_context, label)? {
                Ok(grant) => {
                    transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                    Ok(grant)
                }
                Err(error) => {
                    transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                    Err(error)
                }
            }
        })
    }

    pub fn disable_coordinated_policy(&mut self) -> TreeRingResult<PolicyStatus> {
        let write_context = self.write_context.clone();
        write::retry_locked(|| {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_error_from_rusqlite)?;
            match policy::disable_policy(&transaction, &write_context)? {
                Ok(status) => {
                    transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                    Ok(status)
                }
                Err(error) => {
                    transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                    Err(error)
                }
            }
        })
    }

    pub fn policy_status(&self) -> TreeRingResult<PolicyStatus> {
        self.ensure_policy_schema_available()?;
        policy::policy_status_on_connection(&self.connection)
    }

    pub fn policy_audit(&self, limit: usize) -> TreeRingResult<Vec<AuthorizationAuditEvent>> {
        if !(1..=1000).contains(&limit) {
            return Err(TreeRingError::Validation(
                "policy audit limit must be between 1 and 1000".to_string(),
            ));
        }
        self.ensure_policy_schema_available()?;
        policy::policy_audit_on_connection(&self.connection, limit)
    }

    fn ensure_policy_schema_available(&self) -> TreeRingResult<()> {
        let version = schema::ensure_supported_schema_version(&self.connection)?;
        if version < SQLITE_SCHEMA_VERSION {
            return Err(TreeRingError::Validation(format!(
                "coordinated policy requires SQLite schema version {SQLITE_SCHEMA_VERSION}; found version {version}; complete the offline v0.13 upgrade first"
            )));
        }
        Ok(())
    }

    pub fn put(&mut self, event: &MemoryEvent) -> TreeRingResult<()> {
        let write_context = self.write_context.clone();
        write::retry_locked(|| {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_error_from_rusqlite)?;
            if let policy::AuthorizationOutcome::Denied(error) =
                policy::authorize_event_creates(&transaction, &write_context, "put", &[event])?
            {
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                return Err(error);
            }
            write::put_in_transaction(&transaction, event)?;
            transaction.commit().map_err(sqlite_error_from_rusqlite)?;
            Ok(())
        })
    }

    pub fn put_idempotent(&mut self, event: &MemoryEvent) -> TreeRingResult<PutOutcome> {
        let Some(operation_id) = event.operation_id.as_deref() else {
            self.put(event)?;
            return Ok(PutOutcome::Created);
        };
        write::validate_memory_for_storage(event)?;
        let write_context = self.write_context.clone();
        write::retry_locked(|| {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_error_from_rusqlite)?;
            if let Some(existing) =
                find_memory_by_operation_namespace(&transaction, event, operation_id)?
            {
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                return Ok(PutOutcome::Existing(existing));
            }
            if let policy::AuthorizationOutcome::Denied(error) = policy::authorize_event_creates(
                &transaction,
                &write_context,
                "put_idempotent",
                &[event],
            )? {
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                return Err(error);
            }
            write::put_in_transaction(&transaction, event)?;
            transaction.commit().map_err(sqlite_error_from_rusqlite)?;
            Ok(PutOutcome::Created)
        })
    }

    pub fn put_many(&mut self, events: &[MemoryEvent]) -> TreeRingResult<()> {
        self.put_many_with_dox_guard(events, None)
    }

    /// Persist a DOX batch without overwriting a different source that shares
    /// a legacy stable ID. Legacy rows without root provenance may be adopted
    /// only when the caller has verified the source project's local store.
    pub fn put_dox_many(
        &mut self,
        events: &[MemoryEvent],
        allow_legacy_sources: bool,
    ) -> TreeRingResult<()> {
        self.put_many_with_dox_guard(events, Some(allow_legacy_sources))
    }

    fn put_many_with_dox_guard(
        &mut self,
        events: &[MemoryEvent],
        dox_guard: Option<bool>,
    ) -> TreeRingResult<()> {
        let write_context = self.write_context.clone();
        let event_refs = events.iter().collect::<Vec<_>>();
        write::retry_locked(|| {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_error_from_rusqlite)?;
            if let policy::AuthorizationOutcome::Denied(error) = policy::authorize_event_creates(
                &transaction,
                &write_context,
                if dox_guard.is_some() {
                    "put_dox_many"
                } else {
                    "put_many"
                },
                &event_refs,
            )? {
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                return Err(error);
            }
            {
                let mut insert_memory = transaction
                    .prepare(write::UPSERT_MEMORY_SQL)
                    .map_err(sqlite_error_from_rusqlite)?;
                let mut delete_fts = transaction
                    .prepare("DELETE FROM memory_fts WHERE id = ?")
                    .map_err(sqlite_error_from_rusqlite)?;
                let mut insert_fts = transaction
                    .prepare("INSERT INTO memory_fts (id, summary, details, tags, source_ref) VALUES (?, ?, ?, ?, ?)")
                    .map_err(sqlite_error_from_rusqlite)?;

                for event in events {
                    if let Some(allow_legacy_sources) = dox_guard {
                        validate_dox_source_update(&transaction, event, allow_legacy_sources)?;
                    }
                    write::prepare_memory_write(&transaction, event)?;
                    write::put_with_statements(
                        event,
                        &mut insert_memory,
                        &mut delete_fts,
                        &mut insert_fts,
                    )?;
                }
            }
            transaction.commit().map_err(sqlite_error_from_rusqlite)?;
            Ok(())
        })
    }

    pub fn get(&self, memory_id: &str) -> TreeRingResult<Option<MemoryEvent>> {
        self.connection
            .query_row(
                "SELECT raw_json FROM memories WHERE id = ?",
                params![memory_id],
                search::event_from_row,
            )
            .optional()
            .map_err(sqlite_error_from_rusqlite)?
            .transpose()
    }

    pub fn health(&self, project: &str, alias: &str) -> TreeRingResult<StoreHealth> {
        let sql = format!(
            "WITH live AS (
            SELECT project,created_at, scope='agent' AND operation_id LIKE 'auto-%'
              AND json_extract(source_json,'$.ref') LIKE 'agent-checkpoint:%' AS captured
            FROM memories WHERE superseded_by IS NULL AND sensitivity='normal' {}
        ) SELECT count(*),count(*) FILTER (WHERE project IN (?1,?2)),
          count(*) FILTER (WHERE project IS NULL),
          count(*) FILTER (WHERE project='project' AND project NOT IN (?1,?2)),
          count(*) FILTER (WHERE captured AND project IN (?1,?2)),
          max(unixepoch(created_at)) FILTER (WHERE captured AND project IN (?1,?2)) FROM live",
            search::CURRENT
        );
        self.connection
            .query_row(&sql, params![project, alias], |r| {
                Ok(StoreHealth {
                    live: r.get(0)?,
                    matched_project: r.get(1)?,
                    missing_project: r.get(2)?,
                    placeholder_project: r.get(3)?,
                    captures: r.get(4)?,
                    latest_capture_unix: r.get(5)?,
                })
            })
            .map_err(sqlite_error_from_rusqlite)
    }

    /// Compare only on the same connection. SQLite tracks other writers in
    /// data_version and writes through this connection in total_changes.
    pub fn change_stamp(&self) -> TreeRingResult<(i64, u64)> {
        let version = self
            .connection
            .pragma_query_value(None, "data_version", |row| row.get(0))
            .map_err(sqlite_error_from_rusqlite)?;
        Ok((version, self.connection.total_changes()))
    }

    /// A single snapshot for the console. The inventory counts every record,
    /// while the default browser uses the same live-source rules as recall.
    pub fn review_rows(&self) -> TreeRingResult<Vec<(MemoryEvent, bool)>> {
        let sql = format!(
            "SELECT raw_json, (superseded_by IS NULL {})
            FROM memories ORDER BY created_at DESC, id",
            search::CURRENT
        );
        let mut statement = self
            .connection
            .prepare(&sql)
            .map_err(sqlite_error_from_rusqlite)?;
        let mut rows = statement.query([]).map_err(sqlite_error_from_rusqlite)?;
        let mut records = Vec::new();
        while let Some(row) = rows.next().map_err(sqlite_error_from_rusqlite)? {
            let memory = search::event_from_row(row).map_err(sqlite_error_from_rusqlite)??;
            let current = row
                .get::<_, Option<bool>>(1)
                .map_err(sqlite_error_from_rusqlite)?
                .unwrap_or(false);
            records.push((memory, current));
        }
        Ok(records)
    }

    pub fn list_all(&self, include_superseded: bool) -> TreeRingResult<Vec<MemoryEvent>> {
        list_all_on_connection(&self.connection, include_superseded)
    }

    pub fn search_text(
        &self,
        query: &str,
        include_superseded: bool,
    ) -> TreeRingResult<Vec<MemoryEvent>> {
        self.search_text_limited(query, include_superseded, None)
    }

    pub fn search_text_limited(
        &self,
        query: &str,
        include_superseded: bool,
        limit: Option<usize>,
    ) -> TreeRingResult<Vec<MemoryEvent>> {
        if query.trim().is_empty() {
            return self.list_all(include_superseded);
        }
        let Some(fts_query) = format_plain_text_fts_query(query) else {
            return Ok(Vec::new());
        };
        let mut sql = String::from(
            "SELECT memories.raw_json FROM memory_fts
            JOIN memories ON memories.id = memory_fts.id WHERE memory_fts MATCH ?",
        );
        if !include_superseded {
            sql.push_str(search::CURRENT);
            sql.push_str(" AND memories.superseded_by IS NULL");
        }
        sql.push_str(" ORDER BY rank");
        if limit.is_some() {
            sql.push_str(" LIMIT ?");
        }
        let mut statement = self
            .connection
            .prepare(&sql)
            .map_err(sqlite_error_from_rusqlite)?;
        let rows = if let Some(limit) = limit {
            statement
                .query_map(params![fts_query, limit as i64], search::event_from_row)
                .map_err(sqlite_error_from_rusqlite)?
        } else {
            statement
                .query_map(params![fts_query], search::event_from_row)
                .map_err(sqlite_error_from_rusqlite)?
        };
        search::collect_rows(rows)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn search_text_filtered_limited(
        &self,
        query: &str,
        project: Option<&str>,
        agent_profile: Option<&str>,
        scope: Option<&str>,
        rings: Option<&[String]>,
        event_types: Option<&[String]>,
        include_sensitive: bool,
        include_superseded: bool,
        limit: Option<usize>,
    ) -> TreeRingResult<Vec<MemoryEvent>> {
        self.search_text_filtered_with_context_limited(
            query,
            project,
            agent_profile,
            None,
            None,
            scope,
            rings,
            event_types,
            include_sensitive,
            include_superseded,
            limit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn search_text_filtered_with_context_limited(
        &self,
        query: &str,
        project: Option<&str>,
        agent_profile: Option<&str>,
        workflow_id: Option<&str>,
        session_id: Option<&str>,
        scope: Option<&str>,
        rings: Option<&[String]>,
        event_types: Option<&[String]>,
        include_sensitive: bool,
        include_superseded: bool,
        limit: Option<usize>,
    ) -> TreeRingResult<Vec<MemoryEvent>> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }
        if rings.is_some_and(|rings| rings.is_empty())
            || event_types.is_some_and(|event_types| event_types.is_empty())
        {
            return Ok(Vec::new());
        }
        let Some(fts_query) = format_plain_text_fts_query(query) else {
            return Ok(Vec::new());
        };
        self.search_fts_filtered_limited(
            &fts_query,
            project,
            agent_profile,
            workflow_id,
            session_id,
            scope,
            rings,
            event_types,
            include_sensitive,
            include_superseded,
            limit,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn search_fts_filtered_limited(
        &self,
        fts_query: &str,
        project: Option<&str>,
        agent_profile: Option<&str>,
        workflow_id: Option<&str>,
        session_id: Option<&str>,
        scope: Option<&str>,
        rings: Option<&[String]>,
        event_types: Option<&[String]>,
        include_sensitive: bool,
        include_superseded: bool,
        limit: Option<usize>,
    ) -> TreeRingResult<Vec<MemoryEvent>> {
        let mut sql = String::from(
            r#"
            SELECT memories.raw_json
            FROM memory_fts
            JOIN memories ON memories.id = memory_fts.id
            WHERE memory_fts MATCH ?
            "#,
        );
        let mut parameters = vec![Value::Text(fts_query.to_string())];

        if !include_superseded {
            sql.push_str(search::CURRENT);
            sql.push_str(" AND memories.superseded_by IS NULL");
        }
        if let Some(project) = project {
            sql.push_str(" AND memories.project = ?");
            parameters.push(Value::Text(project.to_string()));
        }
        if let Some(agent_profile) = agent_profile {
            sql.push_str(" AND memories.agent_profile = ?");
            parameters.push(Value::Text(agent_profile.to_string()));
        }
        if let Some(workflow_id) = workflow_id {
            sql.push_str(" AND memories.workflow_id = ?");
            parameters.push(Value::Text(workflow_id.to_string()));
        }
        if let Some(session_id) = session_id {
            sql.push_str(" AND memories.session_id = ?");
            parameters.push(Value::Text(session_id.to_string()));
        }
        if let Some(scope) = scope {
            sql.push_str(" AND memories.scope = ?");
            parameters.push(Value::Text(scope.to_string()));
        }
        if let Some(rings) = rings {
            search::push_in_filter(&mut sql, &mut parameters, "memories.ring", rings);
        }
        if let Some(event_types) = event_types {
            search::push_in_filter(
                &mut sql,
                &mut parameters,
                "memories.event_type",
                event_types,
            );
        }
        if !include_sensitive {
            sql.push_str(" AND memories.sensitivity = 'normal'");
        }
        sql.push_str(" ORDER BY rank");
        if let Some(limit) = limit {
            sql.push_str(" LIMIT ?");
            parameters.push(Value::Integer(limit as i64));
        }

        let mut statement = self
            .connection
            .prepare(&sql)
            .map_err(sqlite_error_from_rusqlite)?;
        let rows = statement
            .query_map(params_from_iter(parameters), search::event_from_row)
            .map_err(sqlite_error_from_rusqlite)?;
        search::collect_rows(rows)
    }

    pub fn supersede(&mut self, old_id: &str, new_id: &str) -> TreeRingResult<()> {
        self.supersede_impl(old_id, new_id, false)
    }

    /// Interactive corrections must point to a distinct, live replacement
    /// in exactly the same visibility partition. Verify under the write lock.
    pub fn supersede_current(&mut self, old_id: &str, new_id: &str) -> TreeRingResult<()> {
        self.supersede_impl(old_id, new_id, true)
    }

    fn supersede_impl(&mut self, old_id: &str, new_id: &str, checked: bool) -> TreeRingResult<()> {
        let write_context = self.write_context.clone();
        write::retry_locked(|| {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_error_from_rusqlite)?;
            if let policy::AuthorizationOutcome::Denied(error) =
                policy::authorize_coordinator_action(
                    &transaction,
                    &write_context,
                    "supersede",
                    Some(old_id),
                )?
            {
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                return Err(error);
            }
            if checked {
                let sql = format!(
                    "SELECT raw_json FROM memories WHERE id IN (?,?)
                    AND superseded_by IS NULL {}",
                    search::CURRENT
                );
                let mut statement = transaction
                    .prepare(&sql)
                    .map_err(sqlite_error_from_rusqlite)?;
                let records = search::collect_rows(
                    statement
                        .query_map(params![old_id, new_id], search::event_from_row)
                        .map_err(sqlite_error_from_rusqlite)?,
                )?;
                if !matches!(records.as_slice(),[a,b] if a.project==b.project &&
                    a.scope==b.scope && a.sensitivity==b.sensitivity &&
                    a.scope_owner()==b.scope_owner())
                {
                    return Err(TreeRingError::Validation(
                        "correction requires two current records in the same project and visibility partition".into()));
                }
            }
            write::supersede_in_transaction(&transaction, old_id, new_id)?;
            transaction.commit().map_err(sqlite_error_from_rusqlite)?;
            Ok(())
        })
    }

    pub fn delete(&mut self, memory_id: &str) -> TreeRingResult<()> {
        let write_context = self.write_context.clone();
        write::retry_locked(|| {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_error_from_rusqlite)?;
            if let policy::AuthorizationOutcome::Denied(error) =
                policy::authorize_coordinator_action(
                    &transaction,
                    &write_context,
                    "delete",
                    Some(memory_id),
                )?
            {
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                return Err(error);
            }
            write::delete_in_transaction(&transaction, memory_id)?;
            transaction.commit().map_err(sqlite_error_from_rusqlite)?;
            Ok(())
        })
    }

    pub fn redact(&mut self, memory_id: &str) -> TreeRingResult<()> {
        let write_context = self.write_context.clone();
        write::retry_locked(|| {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_error_from_rusqlite)?;
            if let policy::AuthorizationOutcome::Denied(error) =
                policy::authorize_coordinator_action(
                    &transaction,
                    &write_context,
                    "redact",
                    Some(memory_id),
                )?
            {
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                return Err(error);
            }
            write::redact_in_transaction(&transaction, memory_id)?;
            transaction.commit().map_err(sqlite_error_from_rusqlite)?;
            Ok(())
        })
    }

    pub fn change_ring(
        &mut self,
        memory_id: &str,
        ring: &str,
        event_type: &str,
    ) -> TreeRingResult<Option<MemoryEvent>> {
        let write_context = self.write_context.clone();
        write::retry_locked(|| {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_error_from_rusqlite)?;
            let Some(mut event) = transaction
                .query_row(
                    "SELECT raw_json FROM memories WHERE id = ?",
                    params![memory_id],
                    search::event_from_row,
                )
                .optional()
                .map_err(sqlite_error_from_rusqlite)?
                .transpose()?
            else {
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                return Ok(None);
            };
            if let policy::AuthorizationOutcome::Denied(error) =
                policy::authorize_coordinator_action(
                    &transaction,
                    &write_context,
                    "change_ring",
                    Some(memory_id),
                )?
            {
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                return Err(error);
            }
            let tombstoned = write::is_redaction_tombstoned(&transaction, memory_id)?;
            event.ring = ring.to_string();
            if !tombstoned {
                event.event_type = event_type.to_string();
            }
            event.updated_at = tree_ring_memory_core::now_iso();
            if ring == "heartwood" {
                event.retention = "durable".to_string();
            }
            write::put_in_transaction(&transaction, &event)?;
            transaction.commit().map_err(sqlite_error_from_rusqlite)?;
            Ok(Some(event))
        })
    }

    pub fn export_jsonl(
        &self,
        include_sensitive: bool,
        include_superseded: bool,
    ) -> TreeRingResult<(String, ExportReport)> {
        let events: Vec<_> = self
            .list_all(include_superseded)?
            .into_iter()
            .filter(|event| include_sensitive || event.sensitivity == "normal")
            .collect();
        let jsonl = encode_jsonl(&events, include_sensitive)?;
        let report = ExportReport {
            memory_count: events.len(),
            sensitive_included: include_sensitive,
            superseded_included: include_superseded,
        };
        Ok((jsonl, report))
    }

    pub fn import_jsonl(
        &mut self,
        input: &str,
        dry_run: bool,
        replace_existing: bool,
    ) -> TreeRingResult<ImportReport> {
        let decoded = decode_jsonl(input)?;
        let events = normalize_import_events(decoded.events)?;
        let mut report = ImportReport {
            valid_count: events.len(),
            inserted_count: 0,
            replaced_count: 0,
            skipped_duplicate_count: 0,
            dry_run,
        };
        if dry_run {
            return Ok(report);
        }

        let write_context = self.write_context.clone();
        let (inserted_count, replaced_count, skipped_duplicate_count) =
            write::retry_locked(|| {
                let transaction = self
                    .connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(sqlite_error_from_rusqlite)?;
                let mut inserted_count = 0;
                let mut replaced_count = 0;
                let mut skipped_duplicate_count = 0;
                let mut planned_writes = Vec::new();
                let mut planned_memory_ids = HashSet::new();
                for event in &events {
                    let database_exists: bool = transaction
                        .query_row(
                            "SELECT EXISTS(SELECT 1 FROM memories WHERE id = ?)",
                            params![&event.id],
                            |row| row.get(0),
                        )
                        .map_err(sqlite_error_from_rusqlite)?;
                    let exists = database_exists || planned_memory_ids.contains(&event.id);
                    if exists && !replace_existing {
                        skipped_duplicate_count += 1;
                        continue;
                    }
                    if exists {
                        replaced_count += 1;
                    } else {
                        inserted_count += 1;
                    }
                    planned_memory_ids.insert(event.id.clone());
                    planned_writes.push(event);
                }

                let target_memory_id = planned_writes
                    .first()
                    .map(|event| event.id.as_str())
                    .or_else(|| events.first().map(|event| event.id.as_str()));
                let authorization = policy::authorize_coordinator_action(
                    &transaction,
                    &write_context,
                    "import_jsonl",
                    target_memory_id,
                )?;
                if let policy::AuthorizationOutcome::Denied(error) = authorization {
                    transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                    return Err(error);
                }

                for event in &planned_writes {
                    write::put_in_transaction(&transaction, event)?;
                }
                for event in planned_writes {
                    for old_id in &event.supersedes {
                        write::supersede_in_transaction(&transaction, old_id, &event.id)?;
                    }
                }
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                Ok((inserted_count, replaced_count, skipped_duplicate_count))
            })?;
        report.inserted_count = inserted_count;
        report.replaced_count = replaced_count;
        report.skipped_duplicate_count = skipped_duplicate_count;
        Ok(report)
    }

    pub fn audit(&self, audit_type: &str) -> TreeRingResult<AuditReport> {
        let events = self.list_all(true)?;
        audit_memories(&events, audit_type)
    }

    pub fn consolidate(
        &mut self,
        request: &ConsolidationRequest,
    ) -> TreeRingResult<ConsolidationReport> {
        SensitivityGuard::default().detect_text_sensitivity(
            [
                request.period_key.as_deref(),
                request.project.as_deref(),
                request.agent_profile.as_deref(),
                request.workflow_id.as_deref(),
                request.session_id.as_deref(),
            ]
            .into_iter()
            .flatten(),
        )?;
        if request.dry_run {
            let events = self.list_all(false)?;
            return consolidate_memories(&events, request);
        }
        let write_context = self.write_context.clone();
        write::retry_locked(|| {
            let transaction = self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(sqlite_error_from_rusqlite)?;
            let events = list_all_on_connection(&transaction, false)?;
            let mut report = consolidate_memories(&events, request)?;
            if report.candidate_count == 0 {
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                return Ok(report);
            }

            let source_ids_json =
                serde_json::to_string(&report.source_memory_ids).map_err(TreeRingError::Json)?;
            if !request.force {
                if let Some(existing) = find_consolidation_on_connection(
                    &transaction,
                    report.period_type.as_str(),
                    &report.period_key,
                    &source_ids_json,
                )? {
                    report.id = existing.id;
                    report.created_at = existing.created_at;
                    report.output_memory_ids = existing.output_memory_ids;
                    report.status = "unchanged".to_string();
                    report.notes = "Matching consolidation already exists.".to_string();
                    report.outputs.clear();
                    transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                    return Ok(report);
                }
            }

            let output_events = report
                .outputs
                .iter()
                .map(|output| output.memory.clone())
                .collect::<Vec<_>>();
            if let policy::AuthorizationOutcome::Denied(error) =
                policy::authorize_coordinator_action(
                    &transaction,
                    &write_context,
                    "consolidate",
                    output_events.first().map(|event| event.id.as_str()),
                )?
            {
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                return Err(error);
            }
            let supersession_pairs = if request.force {
                let previous_outputs = previous_consolidation_outputs_on_connection(
                    &transaction,
                    report.period_type.as_str(),
                    &report.period_key,
                    request,
                )?;
                consolidation_supersession_pairs(&previous_outputs, &output_events)
            } else {
                Vec::new()
            };
            report.status = "created".to_string();
            report.notes = "Consolidation summaries stored.".to_string();
            for event in &output_events {
                write::put_in_transaction(&transaction, event)?;
            }
            for (old_id, new_id) in &supersession_pairs {
                write::supersede_in_transaction(&transaction, old_id, new_id)?;
            }
            insert_consolidation_record(&transaction, &report, &source_ids_json)?;
            transaction.commit().map_err(sqlite_error_from_rusqlite)?;
            Ok(report)
        })
    }

    pub fn maintain(&mut self, request: &MaintenanceRequest) -> TreeRingResult<MaintenanceReport> {
        let apply_expired = !request.dry_run && request.apply_expired;
        let apply_secret_redactions = !request.dry_run && request.apply_secret_redactions;
        let repair_fts = !request.dry_run && request.repair_fts;
        let needs_transaction = apply_expired || apply_secret_redactions || repair_fts;
        let write_context = self.write_context.clone();
        let mut report = if needs_transaction {
            write::retry_locked(|| {
                let transaction = self
                    .connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(sqlite_error_from_rusqlite)?;
                let events = list_all_on_connection(&transaction, true)?;
                let mut transaction_report = plan_maintenance(&events, request);
                transaction_report.fts = fts_report_on_connection(&transaction, false)?;

                let target_memory_id = transaction_report
                    .actions
                    .iter()
                    .find(|action| {
                        (action.action_type == MaintenanceActionType::RedactSecret
                            && apply_secret_redactions)
                            || (action.action_type == MaintenanceActionType::DeleteExpired
                                && apply_expired)
                    })
                    .map(|action| action.memory_id.as_str());
                if repair_fts || target_memory_id.is_some() {
                    if let policy::AuthorizationOutcome::Denied(error) =
                        policy::authorize_coordinator_action(
                            &transaction,
                            &write_context,
                            "maintain",
                            target_memory_id,
                        )?
                    {
                        transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                        return Err(error);
                    }
                }

                for action in &mut transaction_report.actions {
                    if action.action_type == MaintenanceActionType::RedactSecret
                        && apply_secret_redactions
                        && write::redact_in_transaction(&transaction, &action.memory_id)?
                    {
                        action.applied = true;
                    }
                }

                for action in &mut transaction_report.actions {
                    if action.action_type == MaintenanceActionType::DeleteExpired
                        && apply_expired
                        && write::delete_in_transaction(&transaction, &action.memory_id)?
                    {
                        action.applied = true;
                    }
                }

                if repair_fts {
                    lifecycle::rebuild_fts_in_transaction(&transaction)?;
                }
                transaction_report.applied_action_count = transaction_report
                    .actions
                    .iter()
                    .filter(|action| action.applied)
                    .count();
                transaction_report.fts = fts_report_on_connection(&transaction, repair_fts)?;
                transaction.commit().map_err(sqlite_error_from_rusqlite)?;
                Ok(transaction_report)
            })?
        } else {
            let events = self.list_all(true)?;
            let mut report = plan_maintenance(&events, request);
            report.fts = self.fts_report(false)?;
            report
        };

        report.status = maintenance_status(&report);
        Ok(report)
    }

    fn fts_report(&self, repaired: bool) -> TreeRingResult<MaintenanceFtsReport> {
        fts_report_on_connection(&self.connection, repaired)
    }
}

pub struct MemoryRetriever<'a> {
    store: &'a SQLiteMemoryStore,
}

impl<'a> MemoryRetriever<'a> {
    pub fn new(store: &'a SQLiteMemoryStore) -> Self {
        Self { store }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn recall(
        &self,
        query: &str,
        project: Option<&str>,
        agent_profile: Option<&str>,
        scope: Option<&str>,
        rings: Option<&[String]>,
        event_types: Option<&[String]>,
        include_sensitive: bool,
        include_superseded: bool,
        limit: usize,
        explain_ranking: bool,
    ) -> TreeRingResult<Vec<RecallResult>> {
        self.recall_with_options(
            query,
            &RecallOptions {
                project,
                agent_profile,
                workflow_id: None,
                session_id: None,
                scope,
                rings,
                event_types,
                include_sensitive,
                include_superseded,
                limit,
                explain_ranking,
            },
        )
    }

    pub fn recall_with_options(
        &self,
        query: &str,
        options: &RecallOptions<'_>,
    ) -> TreeRingResult<Vec<RecallResult>> {
        self.recall_with_options_until(query, options, None)
    }

    /// Runs recall under a wall-clock deadline and interrupts an in-flight
    /// SQLite statement when the deadline expires.
    pub fn recall_with_options_timeout(
        &self,
        query: &str,
        options: &RecallOptions<'_>,
        timeout: Duration,
    ) -> TreeRingResult<Vec<RecallResult>> {
        self.with_recall_timeout(timeout, |deadline| {
            self.recall_with_options_until(query, options, Some(deadline))
        })
    }

    fn with_recall_timeout<T>(
        &self,
        timeout: Duration,
        recall: impl FnOnce(Instant) -> TreeRingResult<T>,
    ) -> TreeRingResult<T> {
        let started = Instant::now();
        let deadline = started.checked_add(timeout).unwrap_or(started);
        let previous_busy_timeout_ms: u64 = self
            .store
            .connection
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .map_err(sqlite_error_from_rusqlite)?;
        self.store
            .connection
            .busy_timeout(timeout)
            .map_err(sqlite_error_from_rusqlite)?;
        let interrupt = self.store.connection.get_interrupt_handle();
        let (cancel, cancelled) = std::sync::mpsc::channel();
        let watchdog = std::thread::spawn(move || {
            if matches!(
                cancelled.recv_timeout(timeout),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ) {
                interrupt.interrupt();
                true
            } else {
                false
            }
        });

        let result = recall(deadline);
        let _ = cancel.send(());
        let timed_out = watchdog.join().unwrap_or(true) || started.elapsed() >= timeout;
        let restore_result = self
            .store
            .connection
            .busy_timeout(Duration::from_millis(previous_busy_timeout_ms))
            .map_err(sqlite_error_from_rusqlite);
        if timed_out {
            return Err(tree_ring_memory_core::TreeRingError::Validation(
                "recall deadline exceeded".to_string(),
            ));
        }
        restore_result?;
        result
    }

    fn recall_with_options_until(
        &self,
        query: &str,
        options: &RecallOptions<'_>,
        deadline: Option<Instant>,
    ) -> TreeRingResult<Vec<RecallResult>> {
        if query.trim().is_empty() {
            return Ok(Vec::new());
        }

        let mut candidates = Vec::new();
        let candidate_limit = Some(options.limit.saturating_mul(128).clamp(256, 2048));
        for fts_query in ranked_search_queries(query) {
            ensure_recall_deadline(deadline)?;
            candidates = self.store.search_fts_filtered_limited(
                &fts_query,
                options.project,
                options.agent_profile,
                options.workflow_id,
                options.session_id,
                options.scope,
                options.rings,
                options.event_types,
                options.include_sensitive,
                options.include_superseded,
                candidate_limit,
            )?;
            if !candidates.is_empty() {
                break;
            }
        }

        let mut results = Vec::new();
        for memory in candidates {
            ensure_recall_deadline(deadline)?;
            if !matches_filters(
                &memory,
                options.project,
                options.agent_profile,
                options.workflow_id,
                options.session_id,
                options.scope,
                options.rings,
                options.event_types,
                options.include_sensitive,
            ) {
                continue;
            }
            let scored = RecallScorer::score(&memory, query);
            results.push(RecallResult {
                memory,
                score: scored.score,
                ranking: if options.explain_ranking {
                    scored.ranking.factors
                } else {
                    Default::default()
                },
            });
        }
        ensure_recall_deadline(deadline)?;
        search::select(&mut results, options.limit, search::Selection::Explicit);
        Ok(results)
    }
}

fn ensure_recall_deadline(deadline: Option<Instant>) -> TreeRingResult<()> {
    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
        return Err(tree_ring_memory_core::TreeRingError::Validation(
            "recall deadline exceeded".to_string(),
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn matches_filters(
    event: &MemoryEvent,
    project: Option<&str>,
    agent_profile: Option<&str>,
    workflow_id: Option<&str>,
    session_id: Option<&str>,
    scope: Option<&str>,
    rings: Option<&[String]>,
    event_types: Option<&[String]>,
    include_sensitive: bool,
) -> bool {
    if project.is_some_and(|project| event.project.as_deref() != Some(project)) {
        return false;
    }
    if agent_profile.is_some_and(|profile| event.agent_profile.as_deref() != Some(profile)) {
        return false;
    }
    if workflow_id.is_some_and(|workflow| event.workflow_id.as_deref() != Some(workflow)) {
        return false;
    }
    if session_id.is_some_and(|session| event.session_id.as_deref() != Some(session)) {
        return false;
    }
    if scope.is_some_and(|scope| event.scope != scope) {
        return false;
    }
    if rings.is_some_and(|rings| !rings.contains(&event.ring)) {
        return false;
    }
    if event_types.is_some_and(|event_types| !event_types.contains(&event.event_type)) {
        return false;
    }
    if !include_sensitive && event.sensitivity != "normal" {
        return false;
    }
    true
}

fn consolidation_supersession_pairs(
    previous_outputs: &[MemoryEvent],
    new_outputs: &[MemoryEvent],
) -> Vec<(String, String)> {
    if new_outputs.is_empty() {
        return Vec::new();
    }
    previous_outputs
        .iter()
        .enumerate()
        .map(|(index, old)| {
            let target = best_consolidation_replacement(old, new_outputs)
                .unwrap_or_else(|| &new_outputs[index % new_outputs.len()]);
            (old.id.clone(), target.id.clone())
        })
        .collect()
}

fn find_memory_by_operation_namespace(
    connection: &Connection,
    event: &MemoryEvent,
    operation_id: &str,
) -> TreeRingResult<Option<MemoryEvent>> {
    let active = connection
        .query_row(
            r#"
            SELECT raw_json
            FROM memories
            WHERE COALESCE(project, '') = COALESCE(?, '')
              AND COALESCE(workflow_id, '') = COALESCE(?, '')
              AND COALESCE(agent_profile, '') = COALESCE(?, '')
              AND operation_id = ?
            LIMIT 1
            "#,
            params![
                event.project.as_deref(),
                event.workflow_id.as_deref(),
                event.agent_profile.as_deref(),
                operation_id
            ],
            search::event_from_row,
        )
        .optional()
        .map_err(sqlite_error_from_rusqlite)?
        .transpose()?;
    if active.is_some() {
        return Ok(active);
    }
    let claim_hash = write::operation_namespace_hash(event, operation_id);
    connection
        .query_row(
            r#"
            SELECT memories.raw_json
            FROM operation_claims
            JOIN memories ON memories.id = operation_claims.memory_id
            WHERE operation_claims.namespace_hash = ?
            LIMIT 1
            "#,
            params![claim_hash.as_slice()],
            search::event_from_row,
        )
        .optional()
        .map_err(sqlite_error_from_rusqlite)?
        .transpose()
}

fn list_all_on_connection(
    connection: &Connection,
    include_superseded: bool,
) -> TreeRingResult<Vec<MemoryEvent>> {
    let sql = if include_superseded {
        "SELECT raw_json FROM memories ORDER BY created_at DESC"
    } else {
        "SELECT raw_json FROM memories WHERE superseded_by IS NULL ORDER BY created_at DESC"
    };
    let mut statement = connection
        .prepare(sql)
        .map_err(sqlite_error_from_rusqlite)?;
    let rows = statement
        .query_map([], search::event_from_row)
        .map_err(sqlite_error_from_rusqlite)?;
    search::collect_rows(rows)
}

fn fts_report_on_connection(
    connection: &Connection,
    repaired: bool,
) -> TreeRingResult<MaintenanceFtsReport> {
    Ok(MaintenanceFtsReport {
        memory_rows: lifecycle::count_query(connection, "SELECT count(*) FROM memories")?,
        fts_rows: lifecycle::count_query(connection, "SELECT count(*) FROM memory_fts")?,
        missing_fts_rows: lifecycle::count_query(
            connection,
            r#"
            SELECT count(*)
            FROM memories
            LEFT JOIN memory_fts ON memories.id = memory_fts.id
            WHERE memory_fts.id IS NULL
            "#,
        )?,
        orphan_fts_rows: lifecycle::count_query(
            connection,
            r#"
            SELECT count(*)
            FROM memory_fts
            LEFT JOIN memories ON memories.id = memory_fts.id
            WHERE memories.id IS NULL
            "#,
        )?,
        repaired,
    })
}

fn previous_consolidation_outputs_on_connection(
    connection: &Connection,
    period_type: &str,
    period_key: &str,
    request: &ConsolidationRequest,
) -> TreeRingResult<Vec<MemoryEvent>> {
    let mut statement = connection
        .prepare(
            r#"
            SELECT output_memory_ids_json
            FROM consolidations
            WHERE period_type = ?
              AND period_key = ?
              AND status = 'created'
            ORDER BY created_at ASC
            "#,
        )
        .map_err(sqlite_error_from_rusqlite)?;
    let rows = statement
        .query_map(params![period_type, period_key], |row| {
            row.get::<_, String>(0)
        })
        .map_err(sqlite_error_from_rusqlite)?;
    let mut output_ids = Vec::new();
    for row in rows {
        let output_ids_json = row.map_err(sqlite_error_from_rusqlite)?;
        let mut parsed =
            serde_json::from_str::<Vec<String>>(&output_ids_json).map_err(TreeRingError::Json)?;
        output_ids.append(&mut parsed);
    }
    drop(statement);

    let mut outputs = Vec::new();
    for output_id in output_ids {
        if let Some(output) = connection
            .query_row(
                "SELECT raw_json FROM memories WHERE id = ?",
                params![output_id],
                search::event_from_row,
            )
            .optional()
            .map_err(sqlite_error_from_rusqlite)?
            .transpose()?
        {
            if consolidation_context_matches(&output, request) {
                outputs.push(output);
            }
        }
    }
    Ok(outputs)
}

fn consolidation_context_matches(event: &MemoryEvent, request: &ConsolidationRequest) -> bool {
    request
        .project
        .as_ref()
        .is_none_or(|project| event.project.as_ref() == Some(project))
        && request
            .agent_profile
            .as_ref()
            .is_none_or(|profile| event.agent_profile.as_ref() == Some(profile))
        && request
            .workflow_id
            .as_ref()
            .is_none_or(|workflow| event.workflow_id.as_ref() == Some(workflow))
        && request
            .session_id
            .as_ref()
            .is_none_or(|session| event.session_id.as_ref() == Some(session))
}

fn insert_consolidation_record(
    connection: &Connection,
    report: &ConsolidationReport,
    source_ids_json: &str,
) -> TreeRingResult<()> {
    let output_ids_json =
        serde_json::to_string(&report.output_memory_ids).map_err(TreeRingError::Json)?;
    connection
        .execute(
            r#"
            INSERT INTO consolidations (
              id, created_at, period_type, period_key, source_memory_ids_json,
              output_memory_ids_json, status, notes
            ) VALUES (?, ?, ?, ?, ?, ?, ?, ?)
            "#,
            params![
                report.id,
                report.created_at,
                report.period_type.as_str(),
                &report.period_key,
                source_ids_json,
                output_ids_json,
                &report.status,
                &report.notes
            ],
        )
        .map_err(sqlite_error_from_rusqlite)?;
    Ok(())
}

fn find_consolidation_on_connection(
    connection: &Connection,
    period_type: &str,
    period_key: &str,
    source_ids_json: &str,
) -> TreeRingResult<Option<StoredConsolidation>> {
    connection
        .query_row(
            r#"
            SELECT id, created_at, output_memory_ids_json
            FROM consolidations
            WHERE period_type = ?
              AND period_key = ?
              AND source_memory_ids_json = ?
              AND status = 'created'
            ORDER BY created_at DESC
            LIMIT 1
            "#,
            params![period_type, period_key, source_ids_json],
            lifecycle::stored_consolidation_from_row,
        )
        .optional()
        .map_err(sqlite_error_from_rusqlite)?
        .transpose()
}

fn best_consolidation_replacement<'a>(
    old: &MemoryEvent,
    new_outputs: &'a [MemoryEvent],
) -> Option<&'a MemoryEvent> {
    let old_targets = memory_link_targets(old);
    if old_targets.is_empty() {
        return None;
    }
    new_outputs
        .iter()
        .map(|candidate| {
            let candidate_targets = memory_link_targets(candidate);
            let overlap = old_targets.intersection(&candidate_targets).count();
            (overlap, candidate)
        })
        .filter(|(overlap, _candidate)| *overlap > 0)
        .max_by_key(|(overlap, candidate)| (*overlap, std::cmp::Reverse(candidate.id.as_str())))
        .map(|(_overlap, candidate)| candidate)
}

fn memory_link_targets(event: &MemoryEvent) -> HashSet<String> {
    event
        .links
        .iter()
        .filter(|link| link.link_type == "memory")
        .map(|link| link.target.clone())
        .collect()
}

fn maintenance_status(report: &MaintenanceReport) -> String {
    let has_fts_drift = report.fts.missing_fts_rows > 0 || report.fts.orphan_fts_rows > 0;
    let has_unapplied_actions = report.actions.iter().any(|action| !action.applied);
    if !has_fts_drift && !has_unapplied_actions {
        if report.applied_action_count > 0 || report.fts.repaired {
            "applied".to_string()
        } else {
            "clean".to_string()
        }
    } else {
        "planned".to_string()
    }
}

fn normalize_legacy_private_scope_rows(
    transaction: &rusqlite::Transaction<'_>,
) -> TreeRingResult<()> {
    let rows = {
        let mut statement = transaction
            .prepare(
                r#"
                SELECT raw_json
                FROM memories
                WHERE scope IN ('agent', 'workflow', 'session')
                "#,
            )
            .map_err(sqlite_error_from_rusqlite)?;
        let mapped = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(sqlite_error_from_rusqlite)?;
        mapped
            .collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_error_from_rusqlite)?
    };

    for raw_json in rows {
        let mut event: MemoryEvent = serde_json::from_str(&raw_json)?;
        normalize_legacy_private_scope_identity(&mut event)?;
        event.validate()?;
        transaction
            .execute(
                r#"
                UPDATE memories
                SET agent_profile = ?,
                    workflow_id = ?,
                    session_id = ?,
                    review_json = ?,
                    raw_json = ?
                WHERE id = ?
                "#,
                params![
                    event.agent_profile.as_deref(),
                    event.workflow_id.as_deref(),
                    event.session_id.as_deref(),
                    serde_json::to_string(&event.review)?,
                    serde_json::to_string(&event)?,
                    &event.id,
                ],
            )
            .map_err(sqlite_error_from_rusqlite)?;
    }
    Ok(())
}

fn sqlite_error_from_rusqlite(error: rusqlite::Error) -> TreeRingError {
    let is_locked = matches!(
        &error,
        rusqlite::Error::SqliteFailure(failure, _)
            if matches!(failure.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    );
    if is_locked {
        TreeRingError::StorageLocked(error.to_string())
    } else {
        sqlite_error(error.to_string())
    }
}

fn search_terms(query: &str) -> impl Iterator<Item = String> {
    tree_ring_memory_core::recall::terms(query)
        .into_iter()
        .filter(|term| !SEARCH_FILLER_TERMS.contains(&term.as_str()))
}

fn format_plain_text_fts_query(query: &str) -> Option<String> {
    let terms: Vec<_> = search_terms(query)
        .map(|term| format!("\"{term}\""))
        .collect();
    (!terms.is_empty()).then(|| terms.join(" AND "))
}

/// Share the same progressively broader FTS queries across task and exact-filter recall.
/// Keep the partial match bounded and require at least two distinct concepts.
fn ranked_search_queries(query: &str) -> impl Iterator<Item = String> + '_ {
    let strict = search_queries(query)
        .into_iter()
        .filter_map(|q| format_plain_text_fts_query(&q));
    let mut seen = HashSet::new();
    strict
        .chain([false, true].into_iter().filter_map(move |partial| {
            let mut groups = search_terms(query)
                .map(|term| {
                    if term.len() < 4
                        || !term.bytes().all(|c| c.is_ascii_alphabetic())
                        || term.ends_with("ss")
                    {
                        return format!("\"{term}\"");
                    }
                    let base = term.strip_suffix('s').unwrap_or(&term);
                    format!("(\"{base}\" OR \"{base}s\")")
                })
                .collect::<Vec<_>>();
            groups.sort_unstable();
            groups.dedup();
            if !partial {
                return (!groups.is_empty()).then(|| groups.join(" AND "));
            }
            partial_fts_match(&groups)
        }))
        .filter(move |fts| seen.insert(fts.clone()))
}

/// Every pair of distinct indices differs in at least one bit. For each bit
/// require a match on both sides of that partition. This covers all pairs in
/// O(n log n) FTS terms without accepting one weak word from a long task.
fn partial_fts_match(groups: &[String]) -> Option<String> {
    if !(3..=64).contains(&groups.len()) {
        return None;
    }
    let mut clauses = Vec::new();
    let mut bit = 1;
    while bit < groups.len() {
        let mut sides = [Vec::new(), Vec::new()];
        for (i, term) in groups.iter().enumerate() {
            sides[usize::from(i & bit != 0)].push(term.as_str());
        }
        clauses.push(format!(
            "(({}) AND ({}))",
            sides[0].join(" OR "),
            sides[1].join(" OR ")
        ));
        bit <<= 1;
    }
    Some(clauses.join(" OR "))
}

const SEARCH_FILLER_TERMS: &[&str] = &[
    "a", "an", "and", "about", "are", "for", "in", "is", "not", "of", "on", "or", "the", "to",
    "what", "how", "should", "we", "do", "does", "can", "i", "which", "why", "did", "was",
];

fn dox_root_provenance(event: &MemoryEvent) -> TreeRingResult<Option<&str>> {
    let mut roots = event
        .links
        .iter()
        .filter(|link| link.link_type == "dox-root");
    let root = roots.next();
    if roots.next().is_some() || root.is_some_and(|link| link.target.trim().is_empty()) {
        return Err(TreeRingError::Validation(
            "invalid DOX root provenance; expected one non-empty dox-root link; rebuild the source preview or reconcile legacy provenance".to_string(),
        ));
    }
    Ok(root.map(|link| link.target.as_str()))
}

fn validate_dox_source_update(
    connection: &Connection,
    event: &MemoryEvent,
    allow_legacy_sources: bool,
) -> TreeRingResult<()> {
    if event.scope != "dox" || event.source.source_type != "dox" {
        return Err(TreeRingError::Validation(
            "DOX batch requires DOX-scoped events with DOX source provenance".to_string(),
        ));
    }
    let root = dox_root_provenance(event)?.ok_or_else(|| {
        TreeRingError::Validation(
            "DOX batch requires one non-empty dox-root link; rebuild the source preview"
                .to_string(),
        )
    })?;
    let existing = connection
        .query_row(
            "SELECT raw_json FROM memories WHERE id = ?",
            params![event.id],
            search::event_from_row,
        )
        .optional()
        .map_err(sqlite_error_from_rusqlite)?
        .transpose()?;
    let Some(existing) = existing else {
        return Ok(());
    };
    if existing.project != event.project
        || existing.scope != event.scope
        || existing.source.source_type != event.source.source_type
        || existing.source.ref_ != event.source.ref_
    {
        return Err(TreeRingError::Validation(
            "DOX source identity collides with an existing memory; use a separate project store or explicitly reconcile legacy source provenance".to_string(),
        ));
    }
    match dox_root_provenance(&existing)? {
        Some(existing_root) if existing_root == root => Ok(()),
        None if allow_legacy_sources => Ok(()),
        None => Err(TreeRingError::Validation(
            "legacy DOX memory has no root provenance in this shared or custom store; use the source project's local .tree-ring or explicitly reconcile legacy source provenance".to_string(),
        )),
        Some(_) => Err(TreeRingError::Validation(
            "DOX root provenance collides with an existing source; use a separate project store or explicitly reconcile source provenance".to_string(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{Arc, Barrier},
        thread,
    };
    use tempfile::tempdir;
    use tree_ring_memory_core::models::{MemoryLink, MemorySource};

    #[test]
    fn database_path_reports_the_main_filesystem_store() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let store = SQLiteMemoryStore::open(&db_path).unwrap();

        assert_eq!(
            std::fs::canonicalize(store.database_path().unwrap()).unwrap(),
            std::fs::canonicalize(db_path).unwrap()
        );
    }

    #[test]
    fn database_path_rejects_pathless_in_memory_stores() {
        let store = SQLiteMemoryStore::open(":memory:").unwrap();

        assert!(store.database_path().is_err());
    }

    #[test]
    fn public_store_facade_still_covers_write_search_export_import_and_maintenance() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut store = SQLiteMemoryStore::open(&db_path).unwrap();
        let event = MemoryEvent::new("Facade preservation memory.", "lesson").unwrap();
        store.put(&event).unwrap();

        assert!(store.get(&event.id).unwrap().is_some());
        assert_eq!(
            store
                .search_text("facade preservation", false)
                .unwrap()
                .len(),
            1
        );

        let (jsonl, export_report) = store.export_jsonl(false, false).unwrap();
        assert_eq!(export_report.memory_count, 1);

        let target_dir = tempdir().unwrap();
        let mut target = SQLiteMemoryStore::open(target_dir.path().join("memory.sqlite")).unwrap();
        let import_report = target.import_jsonl(&jsonl, false, false).unwrap();
        assert_eq!(import_report.inserted_count, 1);

        let audit = store.audit("all").unwrap();
        assert_eq!(audit.memory_count, 1);

        let maintenance = store.maintain(&MaintenanceRequest::default()).unwrap();
        assert_eq!(maintenance.memory_count, 1);
    }

    #[test]
    fn store_inserts_and_gets_memory() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut event = MemoryEvent::new("SQLite stores portable memory.", "lesson").unwrap();
        event.scope = "project".to_string();
        event.project = Some("demo".to_string());
        event.source = MemorySource {
            source_type: "manual".to_string(),
            ref_: "test".to_string(),
            quote: String::new(),
        };

        store.put(&event).unwrap();
        let loaded = store.get(&event.id).unwrap().unwrap();

        assert_eq!(loaded.summary, "SQLite stores portable memory.");
        assert_eq!(loaded.source.ref_, "test");
    }

    #[test]
    fn store_enables_wal_and_busy_timeout() {
        let dir = tempdir().unwrap();
        let store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let journal_mode: String = store
            .connection_for_testing()
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        let busy_timeout: i64 = store
            .connection_for_testing()
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();

        assert_eq!(journal_mode.to_ascii_lowercase(), "wal");
        assert!(busy_timeout >= 30_000);
    }

    #[test]
    fn read_only_store_sees_committed_rows_in_live_wal() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut writer = SQLiteMemoryStore::open(&db_path).unwrap();
        writer
            .connection_for_testing()
            .execute_batch("PRAGMA wal_autocheckpoint=0; PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
        let event = MemoryEvent::new("Visible from the live WAL.", "lesson").unwrap();

        writer.put(&event).unwrap();

        let wal_path = db_path.with_extension("sqlite-wal");
        assert!(std::fs::metadata(&wal_path).unwrap().len() > 0);
        let reader = SQLiteMemoryStore::open_read_only(&db_path).unwrap();
        assert_eq!(reader.get(&event.id).unwrap().unwrap().id, event.id);
        let query_only: i64 = reader
            .connection_for_testing()
            .query_row("PRAGMA query_only", [], |row| row.get(0))
            .unwrap();
        assert_eq!(query_only, 1);
        assert!(reader
            .connection_for_testing()
            .execute("CREATE TABLE forbidden_write (id INTEGER)", [])
            .is_err());
    }

    #[test]
    fn migrate_adds_multi_agent_columns_and_indexes_to_legacy_database() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        create_legacy_database(&db_path);

        let store = SQLiteMemoryStore::open(&db_path).unwrap();

        for column in ["workflow_id", "session_id", "operation_id"] {
            assert!(schema::memory_column_exists(store.connection_for_testing(), column).unwrap());
        }
        let indexes: HashSet<String> = {
            let mut statement = store
                .connection_for_testing()
                .prepare("SELECT name FROM sqlite_master WHERE type = 'index'")
                .unwrap();
            statement
                .query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        for index in [
            "idx_memories_project",
            "idx_memories_agent_profile",
            "idx_memories_workflow_id",
            "idx_memories_session_id",
            "idx_memories_operation_namespace",
        ] {
            assert!(indexes.contains(index), "missing index {index}");
        }
    }

    #[test]
    fn migration_normalizes_and_round_trips_identity_less_legacy_private_scope() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        create_legacy_database(&db_path);
        let mut legacy =
            MemoryEvent::new("Legacy workflow memory remains portable.", "lesson").unwrap();
        legacy.id = "mem_legacy_workflow_portability".to_string();
        legacy.scope = "workflow".to_string();
        insert_legacy_event(&db_path, &legacy);

        let store = SQLiteMemoryStore::open(&db_path).unwrap();
        let migrated = store.get(&legacy.id).unwrap().unwrap();
        let workflow_id = migrated.workflow_id.as_deref().unwrap();
        assert!(workflow_id.starts_with("legacy-workflow-"));
        assert!(migrated.review.needs_review);
        let stored_workflow_id: String = store
            .connection_for_testing()
            .query_row(
                "SELECT workflow_id FROM memories WHERE id = ?",
                params![&legacy.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_workflow_id, workflow_id);

        let (jsonl, report) = store.export_jsonl(false, false).unwrap();
        assert_eq!(report.memory_count, 1);
        let target_dir = tempdir().unwrap();
        let mut target = SQLiteMemoryStore::open(target_dir.path().join("memory.sqlite")).unwrap();
        assert_eq!(
            target
                .import_jsonl(&jsonl, false, false)
                .unwrap()
                .inserted_count,
            1
        );
        assert_eq!(
            target
                .get(&legacy.id)
                .unwrap()
                .unwrap()
                .workflow_id
                .as_deref(),
            Some(workflow_id)
        );
    }

    #[test]
    fn migration_normalizes_blank_legacy_agent_identity() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        create_legacy_database(&db_path);
        let mut legacy =
            MemoryEvent::new("Legacy blank agent identity is normalized.", "lesson").unwrap();
        legacy.id = "mem_legacy_blank_agent_migration".to_string();
        legacy.scope = "agent".to_string();
        legacy.agent_profile = Some(" \t ".to_string());
        insert_legacy_event(&db_path, &legacy);

        let store = SQLiteMemoryStore::open(&db_path).unwrap();
        let migrated = store.get(&legacy.id).unwrap().unwrap();

        assert!(migrated
            .agent_profile
            .as_deref()
            .is_some_and(|identity| identity.starts_with("legacy-agent-")));
        assert!(migrated.review.needs_review);
        migrated.validate().unwrap();
    }

    #[test]
    fn read_only_legacy_rows_are_normalized_in_memory_without_migration() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        create_legacy_database(&db_path);
        let mut legacy = MemoryEvent::new(
            "Legacy session memory is readable without mutation.",
            "lesson",
        )
        .unwrap();
        legacy.id = "mem_legacy_read_only_session".to_string();
        legacy.scope = "session".to_string();
        insert_legacy_event(&db_path, &legacy);

        let store = SQLiteMemoryStore::open_read_only(&db_path).unwrap();
        let loaded = store.get(&legacy.id).unwrap().unwrap();

        assert!(loaded
            .session_id
            .as_deref()
            .is_some_and(|identity| identity.starts_with("legacy-session-")));
        assert!(loaded.review.needs_review);
        assert!(store.export_jsonl(false, false).is_ok());
        assert!(
            !schema::memory_column_exists(store.connection_for_testing(), "session_id").unwrap()
        );
    }

    #[test]
    fn concurrent_open_serializes_legacy_schema_migration() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        create_legacy_database(&db_path);
        let barrier = Arc::new(Barrier::new(3));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let db_path = db_path.clone();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    SQLiteMemoryStore::open(db_path)
                })
            })
            .collect();

        barrier.wait();
        for handle in handles {
            handle.join().unwrap().unwrap();
        }

        let store = SQLiteMemoryStore::open(&db_path).unwrap();
        for column in ["workflow_id", "session_id", "operation_id"] {
            assert!(schema::memory_column_exists(store.connection_for_testing(), column).unwrap());
        }
    }

    #[test]
    fn current_schema_open_does_not_wait_for_writer_lock() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut writer = SQLiteMemoryStore::open(&db_path).unwrap();
        assert_eq!(
            schema::user_version(writer.connection_for_testing()).unwrap(),
            SQLITE_SCHEMA_VERSION
        );
        let transaction = writer
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        let (result_tx, result_rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            let result = SQLiteMemoryStore::open(&db_path)
                .and_then(|store| schema::user_version(store.connection_for_testing()));
            result_tx.send(result).unwrap();
        });

        let opened_version = result_rx
            .recv_timeout(std::time::Duration::from_secs(1))
            .expect("current-schema open waited for the writer lock")
            .unwrap();
        assert_eq!(opened_version, SQLITE_SCHEMA_VERSION);
        transaction.commit().unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn future_schema_is_rejected_before_writable_configuration_and_for_read_only_open() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("future.sqlite");
        let future_version = SQLITE_SCHEMA_VERSION + 1;
        let connection = Connection::open(&db_path).unwrap();
        connection
            .execute_batch(
                "PRAGMA journal_mode=DELETE; CREATE TABLE sentinel (id INTEGER PRIMARY KEY);",
            )
            .unwrap();
        connection
            .pragma_update(None, "user_version", future_version)
            .unwrap();
        drop(connection);

        let writable_error = SQLiteMemoryStore::open(&db_path)
            .err()
            .expect("future writable schema unexpectedly opened");
        assert!(matches!(
            writable_error,
            TreeRingError::Storage(message)
                if message.contains("unsupported SQLite schema version")
                    && message.contains(&future_version.to_string())
        ));

        let verification = Connection::open(&db_path).unwrap();
        let journal_mode: String = verification
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert_eq!(journal_mode.to_ascii_lowercase(), "delete");
        assert_eq!(schema::user_version(&verification).unwrap(), future_version);
        drop(verification);

        let read_only_error = SQLiteMemoryStore::open_read_only(&db_path)
            .err()
            .expect("future read-only schema unexpectedly opened");
        assert!(matches!(
            read_only_error,
            TreeRingError::Storage(message)
                if message.contains("unsupported SQLite schema version")
                    && message.contains(&future_version.to_string())
        ));
    }

    #[test]
    fn v2_to_v3_migration_repeats_legacy_private_scope_normalization() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut store = SQLiteMemoryStore::open(&db_path).unwrap();
        let mut legacy =
            MemoryEvent::new("Legacy v2 agent identity requires repair.", "lesson").unwrap();
        legacy.scope = "agent".to_string();
        legacy.agent_profile = Some("legacy-agent-before-corruption".to_string());
        store.put(&legacy).unwrap();

        let mut corrupted = legacy.clone();
        corrupted.agent_profile = Some(" \t ".to_string());
        corrupted.review = Default::default();
        store
            .connection_for_testing()
            .execute(
                r#"
                UPDATE memories
                SET agent_profile = ?, review_json = ?, raw_json = ?
                WHERE id = ?
                "#,
                params![
                    corrupted.agent_profile.as_deref(),
                    serde_json::to_string(&corrupted.review).unwrap(),
                    serde_json::to_string(&corrupted).unwrap(),
                    &corrupted.id,
                ],
            )
            .unwrap();
        store
            .connection_for_testing()
            .pragma_update(None, "user_version", 2_i64)
            .unwrap();
        drop(store);

        let migrated = SQLiteMemoryStore::open(&db_path).unwrap();
        let repaired = migrated.get(&legacy.id).unwrap().unwrap();
        assert_eq!(
            schema::user_version(migrated.connection_for_testing()).unwrap(),
            SQLITE_SCHEMA_VERSION
        );
        assert!(repaired
            .agent_profile
            .as_deref()
            .is_some_and(|identity| identity.starts_with("legacy-agent-")));
        assert!(repaired.review.needs_review);
        repaired.validate().unwrap();
    }

    #[test]
    fn writer_protocol_triggers_reject_plain_connections_before_memory_mutation() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut store = SQLiteMemoryStore::open(&db_path).unwrap();
        let protocol: i64 = store
            .connection_for_testing()
            .query_row("SELECT tree_ring_writer_protocol()", [], |row| row.get(0))
            .unwrap();
        assert_eq!(protocol, schema::WRITER_PROTOCOL_VERSION);
        let event = MemoryEvent::new("Protected by writer protocol.", "lesson").unwrap();
        store.put(&event).unwrap();
        let original = store.get(&event.id).unwrap().unwrap();
        drop(store);

        let plain = Connection::open(&db_path).unwrap();
        let insert_error = plain
            .execute(
                r#"
                INSERT INTO memories
                SELECT
                  'mem_plain_writer_insert', created_at, updated_at, project,
                  agent_profile, workflow_id, session_id, operation_id, scope,
                  ring, event_type, summary, details, source_json, tags_json,
                  salience, confidence, sensitivity, retention, expires_at,
                  supersedes_json, superseded_by, links_json, review_json, raw_json
                FROM memories
                WHERE id = ?
                "#,
                params![&event.id],
            )
            .unwrap_err();
        assert!(insert_error
            .to_string()
            .contains(schema::WRITER_PROTOCOL_FUNCTION));

        let update_error = plain
            .execute(
                "UPDATE memories SET summary = 'plain writer update' WHERE id = ?",
                params![&event.id],
            )
            .unwrap_err();
        assert!(update_error
            .to_string()
            .contains(schema::WRITER_PROTOCOL_FUNCTION));

        let delete_error = plain
            .execute("DELETE FROM memories WHERE id = ?", params![&event.id])
            .unwrap_err();
        assert!(delete_error
            .to_string()
            .contains(schema::WRITER_PROTOCOL_FUNCTION));
        drop(plain);

        let verification = SQLiteMemoryStore::open(&db_path).unwrap();
        assert_eq!(verification.get(&event.id).unwrap(), Some(original));
        assert!(verification
            .get("mem_plain_writer_insert")
            .unwrap()
            .is_none());
        assert_eq!(
            lifecycle::count_query(
                verification.connection_for_testing(),
                "SELECT count(*) FROM memories"
            )
            .unwrap(),
            1
        );
        assert_eq!(
            lifecycle::count_query(
                verification.connection_for_testing(),
                "SELECT count(*) FROM memory_fts"
            )
            .unwrap(),
            1
        );
    }

    #[test]
    fn coordinated_policy_persists_only_a_hash_and_returns_capability_once() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut store = SQLiteMemoryStore::open(&db_path).unwrap();
        let initial = store.policy_status().unwrap();
        assert_eq!(initial.mode, PolicyMode::Open);
        assert!(initial.coordinator_label.is_none());
        assert!(initial.enabled_at.is_none());

        let grant = store
            .enable_coordinated_policy(Some("release-coordinator"))
            .unwrap();
        assert_eq!(grant.status.mode, PolicyMode::Coordinated);
        assert_eq!(
            grant.status.coordinator_label.as_deref(),
            Some("release-coordinator")
        );
        assert!(grant.status.enabled_at.is_some());
        assert!(serde_json::to_string(&grant)
            .unwrap()
            .contains(&grant.capability));
        assert!(!format!("{grant:?}").contains(&grant.capability));

        let stored_hash: Vec<u8> = store
            .connection_for_testing()
            .query_row(
                "SELECT capability_hash FROM store_policy WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(stored_hash.len(), 32);
        assert_ne!(stored_hash.as_slice(), grant.capability.as_bytes());
        let audit = store.policy_audit(10).unwrap();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0].action, "policy_enable");
        assert_eq!(audit[0].decision, "allowed");
        assert_eq!(audit[0].origin, "anonymous");
        assert!(matches!(
            store.policy_audit(0),
            Err(TreeRingError::Validation(message))
                if message.contains("between 1 and 1000")
        ));
        assert!(matches!(
            store.policy_audit(usize::MAX),
            Err(TreeRingError::Validation(message))
                if message.contains("between 1 and 1000")
        ));
        drop(store);

        for path in [
            db_path.clone(),
            db_path.with_extension("sqlite-wal"),
            db_path.with_extension("sqlite-shm"),
        ] {
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            assert!(!bytes
                .windows(grant.capability.len())
                .any(|window| window == grant.capability.as_bytes()));
        }

        let reopened = SQLiteMemoryStore::open(&db_path).unwrap();
        assert_eq!(reopened.policy_status().unwrap(), grant.status);
    }

    #[test]
    fn live_capabilities_are_rejected_from_context_labels_and_never_persisted() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut initializer = SQLiteMemoryStore::open(&db_path).unwrap();
        let grant = initializer
            .enable_coordinated_policy(Some("safe-coordinator"))
            .unwrap();
        drop(initializer);
        let wrapped_capability = format!("worker_{}_suffix", grant.capability);

        for rejected_context in [
            WriteContext::new(Some(grant.capability.clone()), None, "context-validation"),
            WriteContext::new(Some(wrapped_capability.clone()), None, "context-validation"),
            WriteContext::new(None, None, wrapped_capability.clone()),
        ] {
            let error = rejected_context.unwrap_err().to_string();
            assert!(!error.contains(&grant.capability));
            assert!(error.contains("secret-like"));
        }

        let coordinator_context =
            WriteContext::new(None, Some(&grant.capability), "label-validation").unwrap();
        let mut coordinator =
            SQLiteMemoryStore::open_with_context(&db_path, coordinator_context).unwrap();
        let error = coordinator
            .rotate_coordinator_capability(Some(&wrapped_capability))
            .unwrap_err()
            .to_string();
        assert!(!error.contains(&grant.capability));
        assert!(error.contains("secret-like"));

        let mut summary_event = MemoryEvent::new(&wrapped_capability, "lesson").unwrap();
        summary_event.scope = "project".to_string();
        summary_event.project = Some("core".to_string());
        let error = coordinator.put(&summary_event).unwrap_err().to_string();
        assert!(error.contains("secret-like"));
        assert!(!error.contains(&grant.capability));
        assert!(coordinator.get(&summary_event.id).unwrap().is_none());

        let mut metadata_event = MemoryEvent::new("Safe summary.", "lesson").unwrap();
        metadata_event.scope = "project".to_string();
        metadata_event.project = Some("core".to_string());
        metadata_event.source.ref_ = wrapped_capability.clone();
        metadata_event.operation_id = Some("secret-metadata-attempt".to_string());
        let error = coordinator
            .put_idempotent(&metadata_event)
            .unwrap_err()
            .to_string();
        assert!(error.contains("secret-like"));
        assert!(!error.contains(&grant.capability));
        assert!(coordinator.get(&metadata_event.id).unwrap().is_none());

        let mut invalid_enum_event = MemoryEvent::new("Safe summary.", "lesson").unwrap();
        invalid_enum_event.ring = wrapped_capability.clone();
        invalid_enum_event.operation_id = Some("secret-enum-attempt".to_string());
        let error = coordinator
            .put_idempotent(&invalid_enum_event)
            .unwrap_err()
            .to_string();
        assert!(error.contains("secret-like"));
        assert!(!error.contains(&grant.capability));
        assert!(coordinator.get(&invalid_enum_event.id).unwrap().is_none());

        let mut batch_safe = MemoryEvent::new("Safe batch member.", "lesson").unwrap();
        batch_safe.scope = "project".to_string();
        batch_safe.project = Some("core".to_string());
        let mut batch_secret = MemoryEvent::new("Secret batch member.", "lesson").unwrap();
        batch_secret.scope = "project".to_string();
        batch_secret.project = Some("core".to_string());
        batch_secret.tags = vec![wrapped_capability.clone()];
        let error = coordinator
            .put_many(&[batch_safe.clone(), batch_secret.clone()])
            .unwrap_err()
            .to_string();
        assert!(error.contains("secret-like"));
        assert!(!error.contains(&grant.capability));
        assert!(coordinator.get(&batch_safe.id).unwrap().is_none());
        assert!(coordinator.get(&batch_secret.id).unwrap().is_none());

        let mut baseline = MemoryEvent::new("Safe baseline.", "lesson").unwrap();
        baseline.scope = "project".to_string();
        baseline.project = Some("core".to_string());
        coordinator.put(&baseline).unwrap();
        let error = coordinator
            .change_ring(&baseline.id, "outer", &wrapped_capability)
            .unwrap_err()
            .to_string();
        assert!(error.contains("secret-like"));
        assert!(!error.contains(&grant.capability));
        assert_eq!(
            coordinator.get(&baseline.id).unwrap().unwrap().event_type,
            "lesson"
        );
        let error = coordinator
            .supersede(&baseline.id, &wrapped_capability)
            .unwrap_err()
            .to_string();
        assert!(error.contains("secret-like"));
        assert!(!error.contains(&grant.capability));
        assert!(coordinator
            .get(&baseline.id)
            .unwrap()
            .unwrap()
            .superseded_by
            .is_none());

        let mut consolidation = ConsolidationRequest::new("manual").unwrap();
        consolidation.period_key = Some(wrapped_capability.clone());
        consolidation.project = Some("core".to_string());
        let error = coordinator
            .consolidate(&consolidation)
            .unwrap_err()
            .to_string();
        assert!(error.contains("secret-like"));
        assert!(!error.contains(&grant.capability));

        coordinator.delete(&wrapped_capability).unwrap();
        let status_json = serde_json::to_string(&coordinator.policy_status().unwrap()).unwrap();
        let audit_json = serde_json::to_string(&coordinator.policy_audit(100).unwrap()).unwrap();
        assert!(!status_json.contains(&grant.capability));
        assert!(!audit_json.contains(&grant.capability));
        assert!(status_json.contains("safe-coordinator"));
        drop(coordinator);

        for path in [
            db_path.clone(),
            db_path.with_extension("sqlite-wal"),
            db_path.with_extension("sqlite-shm"),
        ] {
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            assert!(!bytes
                .windows(grant.capability.len())
                .any(|window| window == grant.capability.as_bytes()));
        }
    }

    #[test]
    fn coordinator_rotation_revokes_the_old_capability_and_disable_requires_the_new_one() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut initializer = SQLiteMemoryStore::open(&db_path).unwrap();
        assert_authorization_denied(initializer.rotate_coordinator_capability(None));
        assert!(initializer.policy_audit(10).unwrap().iter().any(|event| {
            event.action == "policy_rotate"
                && event.decision == "denied"
                && event.reason == "coordinated_policy_not_enabled"
        }));
        let initial_grant = initializer
            .enable_coordinated_policy(Some("coordinator-a"))
            .unwrap();
        drop(initializer);

        let old_context =
            WriteContext::new(None, Some(&initial_grant.capability), "policy-rotation").unwrap();
        let mut old_coordinator =
            SQLiteMemoryStore::open_with_context(&db_path, old_context).unwrap();
        let rotated = old_coordinator
            .rotate_coordinator_capability(Some("coordinator-b"))
            .unwrap();
        assert_ne!(rotated.capability, initial_grant.capability);
        assert_eq!(
            rotated.status.coordinator_label.as_deref(),
            Some("coordinator-b")
        );

        assert_authorization_denied(old_coordinator.disable_coordinated_policy());
        let audit = old_coordinator.policy_audit(10).unwrap();
        assert!(audit.iter().any(|event| {
            event.action == "policy_disable"
                && event.decision == "denied"
                && event.reason == "invalid_coordinator_capability"
        }));
        drop(old_coordinator);

        let new_context =
            WriteContext::new(None, Some(&rotated.capability), "policy-disable").unwrap();
        let mut new_coordinator =
            SQLiteMemoryStore::open_with_context(&db_path, new_context).unwrap();
        let disabled = new_coordinator.disable_coordinated_policy().unwrap();
        assert_eq!(disabled.mode, PolicyMode::Open);
        assert!(disabled.coordinator_label.is_none());
        assert!(disabled.enabled_at.is_none());
        let stored_hash: Option<Vec<u8>> = new_coordinator
            .connection_for_testing()
            .query_row(
                "SELECT capability_hash FROM store_policy WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(stored_hash.is_none());
    }

    #[test]
    fn coordinated_mode_allows_only_new_matching_non_heartwood_agent_events_without_capability() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut initializer = SQLiteMemoryStore::open(&db_path).unwrap();
        let grant = initializer
            .enable_coordinated_policy(Some("coordinator"))
            .unwrap();
        drop(initializer);

        let actor_context =
            WriteContext::new(Some("agent-a".to_string()), None, "agent-worker").unwrap();
        let mut actor_store =
            SQLiteMemoryStore::open_with_context(&db_path, actor_context).unwrap();
        let mut allowed = MemoryEvent::new("Agent-local observation.", "lesson").unwrap();
        allowed.scope = "agent".to_string();
        allowed.agent_profile = Some("agent-a".to_string());
        allowed.ring = "outer".to_string();
        allowed.operation_id = Some("agent-create-1".to_string());
        actor_store.put_idempotent(&allowed).unwrap();
        assert!(matches!(
            actor_store.put_idempotent(&allowed).unwrap(),
            PutOutcome::Existing(_)
        ));

        let mut replacement = allowed.clone();
        replacement.summary = "Attempted replacement.".to_string();
        assert_authorization_denied(actor_store.put(&replacement));
        assert_eq!(
            actor_store.get(&allowed.id).unwrap().unwrap().summary,
            allowed.summary
        );

        let mut heartwood = allowed.clone();
        heartwood.id = "mem_agent_heartwood_denied".to_string();
        heartwood.operation_id = Some("agent-heartwood-1".to_string());
        heartwood.ring = "heartwood".to_string();
        assert_authorization_denied(actor_store.put(&heartwood));

        let mut other_agent = allowed.clone();
        other_agent.id = "mem_other_agent_denied".to_string();
        other_agent.operation_id = Some("other-agent-1".to_string());
        other_agent.agent_profile = Some("agent-b".to_string());
        assert_authorization_denied(actor_store.put(&other_agent));

        let mut shared = allowed.clone();
        shared.id = "mem_shared_scope_denied".to_string();
        shared.operation_id = Some("shared-scope-1".to_string());
        shared.scope = "project".to_string();
        assert_authorization_denied(actor_store.put(&shared));

        let mut batch_allowed = allowed.clone();
        batch_allowed.id = "mem_batch_allowed_candidate".to_string();
        batch_allowed.operation_id = Some("batch-agent-1".to_string());
        let mut batch_denied = shared.clone();
        batch_denied.id = "mem_batch_denied_candidate".to_string();
        batch_denied.operation_id = Some("batch-shared-1".to_string());
        assert_authorization_denied(
            actor_store.put_many(&[batch_allowed.clone(), batch_denied.clone()]),
        );
        assert!(actor_store.get(&batch_allowed.id).unwrap().is_none());
        assert!(actor_store.get(&batch_denied.id).unwrap().is_none());

        let mut duplicate_first = allowed.clone();
        duplicate_first.id = "mem_duplicate_agent_batch".to_string();
        duplicate_first.operation_id = Some("duplicate-agent-1".to_string());
        let mut duplicate_second = duplicate_first.clone();
        duplicate_second.summary = "Second write to the same id.".to_string();
        duplicate_second.operation_id = Some("duplicate-agent-2".to_string());
        assert_authorization_denied(
            actor_store.put_many(&[duplicate_first.clone(), duplicate_second]),
        );
        assert!(actor_store.get(&duplicate_first.id).unwrap().is_none());

        let mut import_candidate = allowed.clone();
        import_candidate.id = "mem_agent_import_denied".to_string();
        import_candidate.operation_id = Some("agent-import-1".to_string());
        let import_jsonl = encode_jsonl(&[import_candidate.clone()], false).unwrap();
        assert_authorization_denied(actor_store.import_jsonl(&import_jsonl, false, false));
        assert!(actor_store.get(&import_candidate.id).unwrap().is_none());
        drop(actor_store);

        let coordinator_context =
            WriteContext::new(None, Some(&grant.capability), "coordinator-worker").unwrap();
        let mut coordinator =
            SQLiteMemoryStore::open_with_context(&db_path, coordinator_context).unwrap();
        coordinator.put(&heartwood).unwrap();
        assert_eq!(
            coordinator.get(&heartwood.id).unwrap().unwrap().ring,
            "heartwood"
        );
        assert!(coordinator.policy_audit(20).unwrap().iter().any(|event| {
            event.action == "put"
                && event.decision == "allowed"
                && event.reason == "valid_coordinator_capability"
                && event.target_memory_id.as_deref() == Some(heartwood.id.as_str())
        }));
    }

    #[test]
    fn coordinated_denials_hash_unsafe_or_secret_audit_targets() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut setup = SQLiteMemoryStore::open(&db_path).unwrap();
        setup
            .enable_coordinated_policy(Some("coordinator"))
            .unwrap();
        drop(setup);

        let context = WriteContext::new(Some("agent-a".to_string()), None, "audit-safety").unwrap();
        let mut store = SQLiteMemoryStore::open_with_context(&db_path, context).unwrap();
        let malicious_target = "bad\nid\u{1b}[31m";
        let capability_target = format!("trcap_v1_{}", "a".repeat(64));
        assert_authorization_denied(store.delete(malicious_target));
        assert_authorization_denied(store.delete(&capability_target));

        let audit = store.policy_audit(2).unwrap();
        assert_eq!(audit.len(), 2);
        for event in audit {
            let target = event.target_memory_id.unwrap();
            assert!(target.starts_with("sha256:"));
            assert_eq!(target.len(), 71);
            assert!(!target.chars().any(char::is_control));
            assert!(!target.contains(malicious_target));
            assert!(!target.contains(&capability_target));
        }
    }

    #[test]
    fn coordinated_denials_cover_every_mutating_api_and_change_only_the_audit_log() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut setup = SQLiteMemoryStore::open(&db_path).unwrap();
        let mut baseline = MemoryEvent::new("Protected project decision.", "decision").unwrap();
        baseline.project = Some("core".to_string());
        baseline.scope = "project".to_string();
        setup.put(&baseline).unwrap();
        let mut replacement_target =
            MemoryEvent::new("Second protected decision.", "decision").unwrap();
        replacement_target.project = Some("core".to_string());
        replacement_target.scope = "project".to_string();
        setup.put(&replacement_target).unwrap();
        let mut expired =
            expired_maintenance_memory("Expired protected cache.", "ephemeral", "outer");
        expired.project = Some("core".to_string());
        expired.scope = "project".to_string();
        setup.put(&expired).unwrap();
        setup
            .enable_coordinated_policy(Some("coordinator"))
            .unwrap();
        let before = storage_snapshot(setup.connection_for_testing());
        drop(setup);

        let actor_context =
            WriteContext::new(Some("agent-a".to_string()), None, "denial-matrix").unwrap();
        let mut store = SQLiteMemoryStore::open_with_context(&db_path, actor_context).unwrap();

        let mut replacement = baseline.clone();
        replacement.summary = "Unauthorized replacement.".to_string();
        assert_authorization_denied(store.put(&replacement));

        let mut idempotent = MemoryEvent::new("Unauthorized idempotent create.", "lesson").unwrap();
        idempotent.scope = "project".to_string();
        idempotent.project = Some("core".to_string());
        idempotent.operation_id = Some("unauthorized-idempotent".to_string());
        assert_authorization_denied(store.put_idempotent(&idempotent));

        let mut allowed_batch_member =
            MemoryEvent::new("Allowed batch candidate.", "lesson").unwrap();
        allowed_batch_member.scope = "agent".to_string();
        allowed_batch_member.agent_profile = Some("agent-a".to_string());
        let mut denied_batch_member =
            MemoryEvent::new("Denied batch candidate.", "lesson").unwrap();
        denied_batch_member.scope = "project".to_string();
        denied_batch_member.project = Some("core".to_string());
        assert_authorization_denied(
            store.put_many(&[allowed_batch_member.clone(), denied_batch_member.clone()]),
        );

        let replacement_jsonl = encode_jsonl(&[replacement.clone()], false).unwrap();
        assert_authorization_denied(store.import_jsonl(&replacement_jsonl, false, true));

        let mut import_supersession =
            MemoryEvent::new("Agent import with protected supersession.", "lesson").unwrap();
        import_supersession.scope = "agent".to_string();
        import_supersession.agent_profile = Some("agent-a".to_string());
        import_supersession.supersedes = vec![baseline.id.clone()];
        let supersession_jsonl = encode_jsonl(&[import_supersession.clone()], false).unwrap();
        assert_authorization_denied(store.import_jsonl(&supersession_jsonl, false, false));

        let mut consolidation = ConsolidationRequest::new("manual").unwrap();
        consolidation.period_key = Some("coordinated-denial".to_string());
        consolidation.project = Some("core".to_string());
        assert_authorization_denied(store.consolidate(&consolidation));
        assert_authorization_denied(store.change_ring(&baseline.id, "heartwood", "decision"));
        assert_authorization_denied(store.supersede(&baseline.id, &replacement_target.id));
        assert_authorization_denied(store.delete(&baseline.id));
        assert_authorization_denied(store.redact(&baseline.id));
        assert_authorization_denied(store.maintain(&MaintenanceRequest {
            dry_run: false,
            apply_expired: true,
            project: Some("core".to_string()),
            ..MaintenanceRequest::default()
        }));

        let import_dry_run = store.import_jsonl(&replacement_jsonl, true, true).unwrap();
        assert!(import_dry_run.dry_run);
        consolidation.dry_run = true;
        assert_eq!(store.consolidate(&consolidation).unwrap().status, "dry_run");
        assert!(store.maintain(&MaintenanceRequest::default()).is_ok());

        let after = storage_snapshot(store.connection_for_testing());
        assert_eq!(after, before);
        let audit = store.policy_audit(100).unwrap();
        for action in [
            "put",
            "put_idempotent",
            "put_many",
            "import_jsonl",
            "consolidate",
            "change_ring",
            "supersede",
            "delete",
            "redact",
            "maintain",
        ] {
            assert!(
                audit
                    .iter()
                    .any(|event| event.action == action && event.decision == "denied"),
                "missing denial audit for {action}"
            );
        }
        assert!(store.get(&allowed_batch_member.id).unwrap().is_none());
        assert!(store.get(&denied_batch_member.id).unwrap().is_none());
        assert!(store.get(&import_supersession.id).unwrap().is_none());
    }

    #[test]
    fn store_searches_fts() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut scar =
            MemoryEvent::new("Avoid stale cache without invalidation.", "warning").unwrap();
        scar.ring = "scar".to_string();
        let mut decision = MemoryEvent::new("Use local SQLite for v0.1.", "decision").unwrap();
        decision.ring = "heartwood".to_string();
        store.put(&scar).unwrap();
        store.put(&decision).unwrap();

        let results = store.search_text("stale cache", false).unwrap();

        assert_eq!(results[0].ring, "scar");
    }

    #[test]
    fn dox_batch_retries_update_only_the_same_source_without_duplicates() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut event = dox_fixture("mem_dox_rules", "project", Some('a'));
        store.put_dox_many(&[event.clone()], false).unwrap();
        event.summary = "Updated source guidance.".to_string();
        store.put_dox_many(&[event.clone()], false).unwrap();
        assert_eq!(store.list_all(true).unwrap(), vec![event]);
        assert_eq!(
            store
                .search_text("Updated source guidance", true)
                .unwrap()
                .len(),
            1
        );
    }

    fn dox_fixture(id: &str, project: &str, root: Option<char>) -> MemoryEvent {
        let mut event = MemoryEvent::new("Source guidance.", "dox_guidance").unwrap();
        event.id = id.to_string();
        event.scope = "dox".to_string();
        event.project = Some(project.to_string());
        event.source.source_type = "dox".to_string();
        event.source.ref_ = "AGENTS.md#rules-1".to_string();
        if let Some(root) = root {
            event.links.push(MemoryLink {
                link_type: "dox-root".to_string(),
                target: root.to_string().repeat(64),
            });
        }
        event
    }

    #[test]
    fn dox_batch_source_collisions_reject_every_write_including_fts() {
        for conflict in 0..5 {
            let dir = tempdir().unwrap();
            let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
            let incoming = dox_fixture("mem_dox_rules", "same-project-name", Some('a'));
            let mut existing = incoming.clone();
            match conflict {
                0 => existing.project = Some("different-project".to_string()),
                1 => existing.links[0].target = "b".repeat(64),
                2 => existing.scope = "project".to_string(),
                3 => existing.source.source_type = "manual".to_string(),
                4 => existing.source.ref_ = "other/AGENTS.md#rules-1".to_string(),
                _ => unreachable!(),
            }
            store.put(&existing).unwrap();
            let mut fresh = incoming.clone();
            fresh.id = "mem_fresh_dox".to_string();
            fresh.summary = "Never persist partial DOX batch.".to_string();
            let error = store
                .put_dox_many(&[fresh.clone(), incoming], true)
                .unwrap_err();
            assert!(
                error.to_string().contains("separate project store"),
                "{conflict}: {error}"
            );
            assert!(store.get(&fresh.id).unwrap().is_none());
            assert_eq!(store.get(&existing.id).unwrap(), Some(existing));
            assert!(store
                .search_text("Never persist partial", true)
                .unwrap()
                .is_empty());
        }
    }

    #[test]
    fn dox_batch_validates_every_incoming_identity_and_root_before_commit() {
        for invalid in 0..5 {
            let dir = tempdir().unwrap();
            let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
            let fresh = dox_fixture("mem_fresh_dox", "project", Some('a'));
            let mut bad = dox_fixture("mem_invalid_dox", "project", Some('a'));
            match invalid {
                0 => bad.scope = "project".to_string(),
                1 => bad.source.source_type = "manual".to_string(),
                2 => bad.links.clear(),
                3 => bad.links[0].target = "  ".to_string(),
                4 => bad.links.push(bad.links[0].clone()),
                _ => unreachable!(),
            }
            assert!(store.put_dox_many(&[fresh, bad], false).is_err());
            assert!(store.list_all(true).unwrap().is_empty());
            let fts_count: i64 = store
                .connection_for_testing()
                .query_row("SELECT count(*) FROM memory_fts", [], |row| row.get(0))
                .unwrap();
            assert_eq!(fts_count, 0);
        }
    }

    #[test]
    fn dox_batch_shared_legacy_requires_explicit_local_store_eligibility() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let legacy = dox_fixture("mem_dox_rules", "project", None);
        store.put(&legacy).unwrap();
        let update = dox_fixture("mem_dox_rules", "project", Some('a'));
        let error = store.put_dox_many(&[update.clone()], false).unwrap_err();
        assert!(error
            .to_string()
            .contains("legacy DOX memory has no root provenance"));
        assert_eq!(store.get(&legacy.id).unwrap(), Some(legacy));
        store.put_dox_many(&[update.clone()], true).unwrap();
        store.put_dox_many(&[update.clone()], false).unwrap();
        assert_eq!(store.get(&update.id).unwrap(), Some(update));
    }

    #[test]
    fn dox_batch_detects_colliding_ids_within_the_same_transaction() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let first = dox_fixture("mem_dox_rules", "same-project-name", Some('a'));
        let second = dox_fixture("mem_dox_rules", "same-project-name", Some('b'));
        assert!(store.put_dox_many(&[first, second], true).is_err());
        assert!(store.list_all(true).unwrap().is_empty());
    }

    #[test]
    fn dox_batch_preserves_coordinated_authorization_and_root_guard() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut store = SQLiteMemoryStore::open(&db_path).unwrap();
        let grant = store
            .enable_coordinated_policy(Some("test-coordinator"))
            .unwrap();
        let event = dox_fixture("mem_dox_rules", "project", Some('a'));
        assert_authorization_denied(store.put_dox_many(&[event.clone()], true));
        assert!(store.list_all(true).unwrap().is_empty());
        assert!(store
            .policy_audit(10)
            .unwrap()
            .iter()
            .any(|row| row.action == "put_dox_many" && row.decision == "denied"));
        let context = WriteContext::new(None, Some(&grant.capability), "dox-test").unwrap();
        let mut coordinator = SQLiteMemoryStore::open_with_context(&db_path, context).unwrap();
        coordinator.put_dox_many(&[event.clone()], false).unwrap();
        let collision = dox_fixture("mem_dox_rules", "project", Some('b'));
        assert!(coordinator.put_dox_many(&[collision], true).is_err());
        assert_eq!(coordinator.get(&event.id).unwrap(), Some(event));
    }

    #[test]
    fn concurrent_dox_batches_cannot_replace_another_root_after_validation() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let store_a = SQLiteMemoryStore::open(&db_path).unwrap();
        let store_b = SQLiteMemoryStore::open(&db_path).unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let workers = [(store_a, 'a'), (store_b, 'b')]
            .into_iter()
            .map(|(mut store, root)| {
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    let shared = dox_fixture("mem_dox_rules", "same-project-name", Some(root));
                    let unique = dox_fixture(
                        &format!("mem_dox_unique_{root}"),
                        "same-project-name",
                        Some(root),
                    );
                    barrier.wait();
                    store.put_dox_many(&[unique, shared], false)
                })
            })
            .collect::<Vec<_>>();
        let outcomes = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(outcomes.iter().filter(|result| result.is_ok()).count(), 1);
        assert!(outcomes
            .iter()
            .filter_map(|result| result.as_ref().err())
            .all(|error| error.to_string().contains("root provenance collides")));
        let store = SQLiteMemoryStore::open(&db_path).unwrap();
        let events = store.list_all(true).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(
            dox_root_provenance(&events[0]).unwrap(),
            dox_root_provenance(&events[1]).unwrap()
        );
    }

    #[test]
    fn ordinary_batch_keeps_existing_upsert_behavior_without_dox_provenance() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let event = MemoryEvent::new("Original ordinary memory.", "lesson").unwrap();
        let mut update = event.clone();
        update.summary = "Updated ordinary memory.".to_string();
        store.put_many(&[event, update.clone()]).unwrap();
        assert_eq!(store.list_all(true).unwrap(), vec![update]);
    }

    #[test]
    fn put_many_inserts_memory_and_fts_rows_in_one_batch() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let events: Vec<_> = (0..5)
            .map(|index| MemoryEvent::new(format!("Batch memory {index}"), "lesson").unwrap())
            .collect();

        store.put_many(&events).unwrap();

        let memory_count: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM memories", [], |row| row.get(0))
            .unwrap();
        let fts_count: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM memory_fts", [], |row| row.get(0))
            .unwrap();
        assert_eq!(memory_count, 5);
        assert_eq!(fts_count, 5);
    }

    #[test]
    fn put_idempotent_returns_existing_without_replacing_a_different_id() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut first = MemoryEvent::new("First operation result.", "lesson").unwrap();
        first.project = Some("core".to_string());
        first.workflow_id = Some("workflow-1".to_string());
        first.agent_profile = Some("agent-a".to_string());
        first.operation_id = Some("operation-1".to_string());
        let mut duplicate = first.clone();
        duplicate.id = "mem_duplicate_operation".to_string();
        duplicate.summary = "A retry with a different id.".to_string();

        assert_eq!(store.put_idempotent(&first).unwrap(), PutOutcome::Created);
        let outcome = store.put_idempotent(&duplicate).unwrap();

        match outcome {
            PutOutcome::Existing(existing) => assert_eq!(existing.id, first.id),
            PutOutcome::Created => panic!("duplicate operation unexpectedly created a row"),
        }
        assert!(store.get(&duplicate.id).unwrap().is_none());
        assert!(store.put(&duplicate).is_err());
        assert_eq!(
            store.get(&first.id).unwrap().unwrap().summary,
            "First operation result."
        );
    }

    #[test]
    fn concurrent_put_idempotent_claims_operation_once() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        SQLiteMemoryStore::open(&db_path).unwrap();
        let barrier = Arc::new(Barrier::new(3));
        let handles: Vec<_> = (0..2)
            .map(|index| {
                let db_path = db_path.clone();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    let mut event =
                        MemoryEvent::new(format!("Concurrent operation {index}."), "lesson")
                            .unwrap();
                    event.project = Some("core".to_string());
                    event.workflow_id = Some("workflow-1".to_string());
                    event.agent_profile = Some("agent-a".to_string());
                    event.operation_id = Some("operation-1".to_string());
                    let mut store = SQLiteMemoryStore::open(db_path).unwrap();
                    barrier.wait();
                    store.put_idempotent(&event).unwrap()
                })
            })
            .collect();

        barrier.wait();
        let outcomes: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();

        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| matches!(outcome, PutOutcome::Created))
                .count(),
            1
        );
        assert_eq!(
            outcomes
                .iter()
                .filter(|outcome| matches!(outcome, PutOutcome::Existing(_)))
                .count(),
            1
        );
        let store = SQLiteMemoryStore::open(&db_path).unwrap();
        let rows: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM memories", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn recall_filters_sensitive_and_boosts_scars() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let normal = MemoryEvent::new("Normal memory", "lesson").unwrap();
        let mut sensitive = MemoryEvent::new("Private bank account note", "lesson").unwrap();
        sensitive.sensitivity = "financial".to_string();
        let mut scar = MemoryEvent::new("Avoid stale frontend cache.", "warning").unwrap();
        scar.ring = "scar".to_string();
        scar.confidence = 0.7;
        store.put(&normal).unwrap();
        store.put(&sensitive).unwrap();
        store.put(&scar).unwrap();

        let results = MemoryRetriever::new(&store)
            .recall(
                "failure stale cache",
                None,
                None,
                None,
                None,
                None,
                false,
                false,
                8,
                true,
            )
            .unwrap();

        assert_eq!(results[0].memory.ring, "scar");
        assert!(!results
            .iter()
            .any(|result| result.memory.sensitivity == "financial"));
    }

    #[test]
    fn recall_deadline_restores_the_configured_busy_timeout_on_all_paths() {
        let dir = tempdir().unwrap();
        let store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let configured: u64 = store
            .connection_for_testing()
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        let retriever = MemoryRetriever::new(&store);

        let error = retriever
            .recall_with_options_timeout(
                "startup constraints",
                &RecallOptions::default(),
                Duration::ZERO,
            )
            .unwrap_err();
        assert_eq!(error.to_string(), "recall deadline exceeded");
        let after_timeout: u64 = store
            .connection_for_testing()
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(after_timeout, configured);

        retriever
            .recall_with_options_timeout(
                "startup constraints",
                &RecallOptions::default(),
                Duration::from_secs(1),
            )
            .unwrap();
        let after_success: u64 = store
            .connection_for_testing()
            .query_row("PRAGMA busy_timeout", [], |row| row.get(0))
            .unwrap();
        assert_eq!(after_success, configured);
    }

    #[test]
    fn recall_filters_project_before_candidate_limit() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut events = Vec::new();
        for index in 0..300 {
            let mut event = MemoryEvent::new(
                format!("Shared bottleneck recall distractor {index}"),
                "lesson",
            )
            .unwrap();
            event.project = Some("other-project".to_string());
            events.push(event);
        }
        let mut target = MemoryEvent::new("Shared bottleneck recall target", "lesson").unwrap();
        target.project = Some("target-project".to_string());
        let target_id = target.id.clone();
        events.push(target);
        store.put_many(&events).unwrap();

        let results = MemoryRetriever::new(&store)
            .recall(
                "shared bottleneck recall",
                Some("target-project"),
                None,
                None,
                None,
                None,
                false,
                false,
                1,
                false,
            )
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory.id, target_id);
    }

    #[test]
    fn recall_filters_workflow_and_session_before_candidate_limit() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut events = Vec::new();
        for index in 0..300 {
            let mut event = MemoryEvent::new(
                format!("Workflow partition bottleneck distractor {index}"),
                "lesson",
            )
            .unwrap();
            event.workflow_id = Some("other-workflow".to_string());
            event.session_id = Some("target-session".to_string());
            events.push(event);
        }
        let mut workflow_target =
            MemoryEvent::new("Workflow partition bottleneck target", "lesson").unwrap();
        workflow_target.workflow_id = Some("target-workflow".to_string());
        workflow_target.session_id = Some("target-session".to_string());
        let workflow_target_id = workflow_target.id.clone();
        events.push(workflow_target);
        for index in 0..300 {
            let mut event = MemoryEvent::new(
                format!("Session partition bottleneck distractor {index}"),
                "lesson",
            )
            .unwrap();
            event.workflow_id = Some("target-workflow".to_string());
            event.session_id = Some("other-session".to_string());
            events.push(event);
        }
        let mut session_target =
            MemoryEvent::new("Session partition bottleneck target", "lesson").unwrap();
        session_target.workflow_id = Some("target-workflow".to_string());
        session_target.session_id = Some("target-session".to_string());
        let session_target_id = session_target.id.clone();
        events.push(session_target);
        store.put_many(&events).unwrap();
        let options = RecallOptions {
            workflow_id: Some("target-workflow"),
            session_id: Some("target-session"),
            limit: 1,
            ..RecallOptions::default()
        };

        let workflow_results = MemoryRetriever::new(&store)
            .recall_with_options("workflow partition bottleneck", &options)
            .unwrap();
        let session_results = MemoryRetriever::new(&store)
            .recall_with_options("session partition bottleneck", &options)
            .unwrap();

        assert_eq!(workflow_results[0].memory.id, workflow_target_id);
        assert_eq!(session_results[0].memory.id, session_target_id);
    }

    #[test]
    fn recall_strict_all_term_match_wins_before_fallback() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut partial =
            MemoryEvent::new("Cache invalidation rollout reminder.", "lesson").unwrap();
        partial.salience = 1.0;
        partial.confidence = 1.0;
        let partial_id = partial.id.clone();
        let mut strict =
            MemoryEvent::new("Cache invalidation canary rollout reminder.", "lesson").unwrap();
        strict.salience = 0.1;
        strict.confidence = 0.1;
        let strict_id = strict.id.clone();
        store.put(&partial).unwrap();
        store.put(&strict).unwrap();

        let results = MemoryRetriever::new(&store)
            .recall(
                "cache invalidation canary",
                None,
                None,
                None,
                None,
                None,
                false,
                false,
                8,
                false,
            )
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory.id, strict_id);
        assert!(!results.iter().any(|result| result.memory.id == partial_id));
    }

    #[test]
    fn recall_falls_back_to_partial_term_match_after_strict_misses() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let target = MemoryEvent::new(
            "Quality adapter recalled approved fixture evidence.",
            "lesson",
        )
        .unwrap();
        let target_id = target.id.clone();
        store.put(&target).unwrap();

        let results = MemoryRetriever::new(&store)
            .recall(
                "quality adapter missing transcript",
                None,
                None,
                None,
                None,
                None,
                false,
                false,
                8,
                false,
            )
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory.id, target_id);
    }

    #[test]
    fn recall_fallback_keeps_default_filters_before_candidate_limit() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut events = Vec::new();
        for index in 0..300 {
            let mut event = MemoryEvent::new(
                format!("Workflow fallback recall distractor {index}"),
                "lesson",
            )
            .unwrap();
            event.project = Some("other-project".to_string());
            events.push(event);
        }
        let mut sensitive =
            MemoryEvent::new("Workflow fallback recall sensitive target", "lesson").unwrap();
        sensitive.project = Some("target-project".to_string());
        sensitive.sensitivity = "private".to_string();
        events.push(sensitive);
        let mut superseded =
            MemoryEvent::new("Workflow fallback recall superseded target", "lesson").unwrap();
        superseded.project = Some("target-project".to_string());
        superseded.superseded_by = Some("replacement-memory".to_string());
        events.push(superseded);
        let mut target = MemoryEvent::new("Workflow fallback recall target", "lesson").unwrap();
        target.project = Some("target-project".to_string());
        let target_id = target.id.clone();
        events.push(target);
        store.put_many(&events).unwrap();

        let results = MemoryRetriever::new(&store)
            .recall(
                "workflow fallback recall impossible",
                Some("target-project"),
                None,
                None,
                None,
                None,
                false,
                false,
                1,
                false,
            )
            .unwrap();

        assert_eq!(results.len(), 1);
        assert_eq!(results[0].memory.id, target_id);
    }

    #[test]
    fn redact_clears_fts_and_raw_payload() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut event = MemoryEvent::new("Legacy memory with secret metadata.", "lesson").unwrap();
        event.source.ref_ = "sk-proj-abcdefghijklmnopqrstuvwxyz1234567890".to_string();
        event.sensitivity = "secret".to_string();
        put_legacy_event_unchecked_for_testing(&mut store, &event);

        store.redact(&event.id).unwrap();

        let redacted = store.get(&event.id).unwrap().unwrap();
        assert_eq!(redacted.summary, "[REDACTED]");
        assert_eq!(redacted.sensitivity, "private");
        assert!(store
            .search_text("sk-proj-abcdefghijklmnopqrstuvwxyz1234567890", true)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn redaction_preserves_operation_claim_against_exact_retry() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut event = MemoryEvent::new("Payload that must stay forgotten.", "lesson").unwrap();
        event.project = Some("core".to_string());
        event.workflow_id = Some("workflow-1".to_string());
        event.agent_profile = Some("agent-a".to_string());
        event.operation_id = Some("operation-1".to_string());
        assert_eq!(store.put_idempotent(&event).unwrap(), PutOutcome::Created);

        store.redact(&event.id).unwrap();
        let mut retry = event.clone();
        retry.id = "mem_exact_retry_after_redaction".to_string();
        let outcome = store.put_idempotent(&retry).unwrap();

        match outcome {
            PutOutcome::Existing(existing) => {
                assert_eq!(existing.id, event.id);
                assert_eq!(existing.summary, "[REDACTED]");
                assert!(existing.operation_id.is_none());
            }
            PutOutcome::Created => panic!("redacted operation claim was unexpectedly released"),
        }
        assert!(store.get(&retry.id).unwrap().is_none());
        assert!(store.put(&retry).is_err());
        let scrubbed_columns: [Option<String>; 5] = store
            .connection_for_testing()
            .query_row(
                r#"
                SELECT project, agent_profile, workflow_id, session_id, operation_id
                FROM memories
                WHERE id = ?
                "#,
                params![&event.id],
                |row| {
                    Ok([
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ])
                },
            )
            .unwrap();
        assert_eq!(scrubbed_columns, [None, None, None, None, None]);
        let (claim_hash, claim_memory_id): (Vec<u8>, String) = store
            .connection_for_testing()
            .query_row(
                "SELECT namespace_hash, memory_id FROM operation_claims",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(claim_hash.len(), 32);
        assert_eq!(claim_memory_id, event.id);
        assert!(!claim_hash
            .windows("operation-1".len())
            .any(|window| window == b"operation-1"));
        let rows: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM memories", [], |row| row.get(0))
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[test]
    fn redacted_id_cannot_be_resurrected_by_put_or_replacement_import() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let original = MemoryEvent::new(
            "Payload that replacement import must not restore.",
            "lesson",
        )
        .unwrap();
        store.put(&original).unwrap();
        store.redact(&original.id).unwrap();

        let mut replacement = original.clone();
        replacement.summary = "Resurrected payload.".to_string();
        assert!(store.put(&replacement).is_err());

        let jsonl = encode_jsonl(&[replacement], false).unwrap();
        assert!(store.import_jsonl(&jsonl, false, true).is_err());

        let retained = store.get(&original.id).unwrap().unwrap();
        assert_eq!(retained.summary, "[REDACTED]");
        assert_eq!(retained.event_type, "redacted");
        let tombstones: i64 = store
            .connection_for_testing()
            .query_row(
                "SELECT count(*) FROM redaction_tombstones WHERE memory_id = ?",
                params![&original.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(tombstones, 1);
    }

    #[test]
    fn replacing_active_operation_preserves_old_namespace_until_hard_delete() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut original = MemoryEvent::new("Original operation payload.", "lesson").unwrap();
        original.project = Some("core".to_string());
        original.workflow_id = Some("workflow-1".to_string());
        original.agent_profile = Some("agent-a".to_string());
        original.operation_id = Some("operation-a".to_string());
        store.put(&original).unwrap();

        let mut replacement = original.clone();
        replacement.summary = "Replacement operation payload.".to_string();
        replacement.operation_id = Some("operation-b".to_string());
        store.put(&replacement).unwrap();

        let mut retry = original.clone();
        retry.id = "mem_retry_replaced_operation".to_string();
        let outcome = store.put_idempotent(&retry).unwrap();
        match outcome {
            PutOutcome::Existing(existing) => {
                assert_eq!(existing.id, original.id);
                assert_eq!(existing.operation_id.as_deref(), Some("operation-b"));
            }
            PutOutcome::Created => panic!("replaced operation namespace was unexpectedly released"),
        }
        assert!(store.get(&retry.id).unwrap().is_none());

        store.delete(&original.id).unwrap();
        assert_eq!(store.put_idempotent(&retry).unwrap(), PutOutcome::Created);
    }

    #[test]
    fn hard_delete_removes_redacted_operation_claim() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut event = MemoryEvent::new("Deleted operation payload.", "lesson").unwrap();
        event.project = Some("core".to_string());
        event.operation_id = Some("operation-delete".to_string());
        store.put(&event).unwrap();
        store.redact(&event.id).unwrap();

        store.delete(&event.id).unwrap();

        let claims: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM operation_claims", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(claims, 0);
        let tombstones: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM redaction_tombstones", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(tombstones, 0);
        let mut retry = event.clone();
        retry.id = "mem_retry_after_hard_delete".to_string();
        assert_eq!(store.put_idempotent(&retry).unwrap(), PutOutcome::Created);
    }

    #[test]
    fn concurrent_redact_and_supersede_preserve_both_monotonic_changes() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut setup = SQLiteMemoryStore::open(&db_path).unwrap();
        let event = MemoryEvent::new("Secret payload must not be resurrected.", "lesson").unwrap();
        let event_id = event.id.clone();
        setup.put(&event).unwrap();
        drop(setup);

        let barrier = Arc::new(Barrier::new(3));
        let redact_handle = {
            let db_path = db_path.clone();
            let event_id = event_id.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let mut store = SQLiteMemoryStore::open(db_path).unwrap();
                barrier.wait();
                store.redact(&event_id).unwrap();
            })
        };
        let supersede_handle = {
            let db_path = db_path.clone();
            let event_id = event_id.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let mut store = SQLiteMemoryStore::open(db_path).unwrap();
                barrier.wait();
                store.supersede(&event_id, "mem_replacement").unwrap();
            })
        };

        barrier.wait();
        redact_handle.join().unwrap();
        supersede_handle.join().unwrap();

        let store = SQLiteMemoryStore::open(&db_path).unwrap();
        let updated = store.get(&event_id).unwrap().unwrap();
        assert_eq!(updated.summary, "[REDACTED]");
        assert_eq!(updated.superseded_by.as_deref(), Some("mem_replacement"));
        assert!(!serde_json::to_string(&updated)
            .unwrap()
            .contains("Secret payload"));
    }

    #[test]
    fn concurrent_ring_change_reloads_redacted_row_under_write_lock() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut setup = SQLiteMemoryStore::open(&db_path).unwrap();
        let event = MemoryEvent::new("Sensitive payload must stay gone.", "lesson").unwrap();
        let event_id = event.id.clone();
        setup.put(&event).unwrap();
        drop(setup);

        let barrier = Arc::new(Barrier::new(3));
        let redact_handle = {
            let db_path = db_path.clone();
            let event_id = event_id.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let mut store = SQLiteMemoryStore::open(db_path).unwrap();
                barrier.wait();
                store.redact(&event_id).unwrap();
            })
        };
        let promote_handle = {
            let db_path = db_path.clone();
            let event_id = event_id.clone();
            let barrier = Arc::clone(&barrier);
            thread::spawn(move || {
                let mut store = SQLiteMemoryStore::open(db_path).unwrap();
                barrier.wait();
                store
                    .change_ring(&event_id, "heartwood", "decision")
                    .unwrap();
            })
        };

        barrier.wait();
        redact_handle.join().unwrap();
        promote_handle.join().unwrap();

        let store = SQLiteMemoryStore::open(&db_path).unwrap();
        let updated = store.get(&event_id).unwrap().unwrap();
        assert_eq!(updated.summary, "[REDACTED]");
        assert_eq!(updated.ring, "heartwood");
        assert_eq!(updated.retention, "durable");
        assert!(!serde_json::to_string(&updated)
            .unwrap()
            .contains("Sensitive payload"));
    }

    #[test]
    fn export_jsonl_excludes_sensitive_and_superseded_by_default() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let normal = MemoryEvent::new("Normal export memory.", "lesson").unwrap();
        let mut sensitive = MemoryEvent::new("Private diagnosis export memory.", "lesson").unwrap();
        sensitive.sensitivity = "health".to_string();
        let mut superseded = MemoryEvent::new("Superseded export memory.", "lesson").unwrap();
        superseded.superseded_by = Some(normal.id.clone());
        store.put(&normal).unwrap();
        store.put(&sensitive).unwrap();
        store.put(&superseded).unwrap();

        let (jsonl, report) = store.export_jsonl(false, false).unwrap();

        assert_eq!(report.memory_count, 1);
        assert!(jsonl.contains("Normal export memory."));
        assert!(!jsonl.contains("Private diagnosis"));
        assert!(!jsonl.contains("Superseded export memory."));
    }

    #[test]
    fn import_jsonl_dry_run_validates_without_writing() {
        let source_dir = tempdir().unwrap();
        let target_dir = tempdir().unwrap();
        let mut source = SQLiteMemoryStore::open(source_dir.path().join("memory.sqlite")).unwrap();
        let event = MemoryEvent::new("Dry run import memory.", "lesson").unwrap();
        source.put(&event).unwrap();
        let (jsonl, _) = source.export_jsonl(false, false).unwrap();
        let mut target = SQLiteMemoryStore::open(target_dir.path().join("memory.sqlite")).unwrap();

        let report = target.import_jsonl(&jsonl, true, false).unwrap();

        assert_eq!(report.valid_count, 1);
        assert_eq!(report.inserted_count, 0);
        assert!(target.list_all(false).unwrap().is_empty());
    }

    #[test]
    fn import_jsonl_skips_duplicates_unless_replace_is_enabled() {
        let source_dir = tempdir().unwrap();
        let target_dir = tempdir().unwrap();
        let mut source = SQLiteMemoryStore::open(source_dir.path().join("memory.sqlite")).unwrap();
        let original = MemoryEvent::new("Original import memory.", "lesson").unwrap();
        source.put(&original).unwrap();
        let (jsonl, _) = source.export_jsonl(false, false).unwrap();
        let mut target = SQLiteMemoryStore::open(target_dir.path().join("memory.sqlite")).unwrap();

        let first = target.import_jsonl(&jsonl, false, false).unwrap();
        let duplicate = target.import_jsonl(&jsonl, false, false).unwrap();

        assert_eq!(first.inserted_count, 1);
        assert_eq!(duplicate.inserted_count, 0);
        assert_eq!(duplicate.skipped_duplicate_count, 1);

        let mut replacement = original.clone();
        replacement.summary = "Replacement import memory.".to_string();
        let replacement_jsonl = encode_jsonl(&[replacement.clone()], false).unwrap();
        let replaced = target
            .import_jsonl(&replacement_jsonl, false, true)
            .unwrap();

        assert_eq!(replaced.replaced_count, 1);
        assert_eq!(
            target.get(&replacement.id).unwrap().unwrap().summary,
            "Replacement import memory."
        );
    }

    #[test]
    fn import_jsonl_preserves_duplicate_order_within_one_file() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let first = MemoryEvent::new("First duplicate import memory.", "lesson").unwrap();
        let mut second = first.clone();
        second.summary = "Second duplicate import memory.".to_string();
        let duplicate_jsonl = encode_jsonl(&[first.clone(), second.clone()], false).unwrap();

        let skipped = store.import_jsonl(&duplicate_jsonl, false, false).unwrap();

        assert_eq!(skipped.inserted_count, 1);
        assert_eq!(skipped.replaced_count, 0);
        assert_eq!(skipped.skipped_duplicate_count, 1);
        assert_eq!(
            store.get(&first.id).unwrap().unwrap().summary,
            "First duplicate import memory."
        );

        let replaced = store.import_jsonl(&duplicate_jsonl, false, true).unwrap();

        assert_eq!(replaced.inserted_count, 0);
        assert_eq!(replaced.replaced_count, 2);
        assert_eq!(replaced.skipped_duplicate_count, 0);
        assert_eq!(
            store.get(&first.id).unwrap().unwrap().summary,
            "Second duplicate import memory."
        );
    }

    #[test]
    fn import_jsonl_reclassifies_sensitive_and_blocks_secrets() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut health =
            MemoryEvent::new("Private diagnosis imported as normal.", "lesson").unwrap();
        health.sensitivity = "normal".to_string();
        let health_jsonl = encode_jsonl(&[health.clone()], false).unwrap();

        let report = store.import_jsonl(&health_jsonl, false, false).unwrap();

        assert_eq!(report.inserted_count, 1);
        assert_eq!(
            store.get(&health.id).unwrap().unwrap().sensitivity,
            "health"
        );

        let secret = MemoryEvent::new(
            "Imported secret sk-proj-abcdefghijklmnopqrstuvwxyz1234567890 must fail.",
            "lesson",
        )
        .unwrap();
        let secret_jsonl = encode_jsonl(&[secret], false).unwrap();

        let err = store
            .import_jsonl(&secret_jsonl, false, false)
            .unwrap_err()
            .to_string();

        assert!(err.contains("blocked"));
    }

    #[test]
    fn import_jsonl_applies_supersedes_to_existing_target_memory() {
        let source_dir = tempdir().unwrap();
        let target_dir = tempdir().unwrap();
        let mut source = SQLiteMemoryStore::open(source_dir.path().join("memory.sqlite")).unwrap();
        let mut target = SQLiteMemoryStore::open(target_dir.path().join("memory.sqlite")).unwrap();
        let old = MemoryEvent::new("Old imported decision.", "decision").unwrap();
        let mut new = MemoryEvent::new("New imported decision.", "decision").unwrap();
        new.supersedes = vec![old.id.clone()];
        target.put(&old).unwrap();
        source.put(&new).unwrap();
        let (jsonl, _) = source.export_jsonl(false, false).unwrap();

        let report = target.import_jsonl(&jsonl, false, false).unwrap();

        assert_eq!(report.inserted_count, 1);
        assert_eq!(
            target.get(&old.id).unwrap().unwrap().superseded_by,
            Some(new.id.clone())
        );
        let active_ids: Vec<_> = target
            .list_all(false)
            .unwrap()
            .into_iter()
            .map(|event| event.id)
            .collect();
        assert_eq!(active_ids, vec![new.id]);
    }

    #[test]
    fn import_jsonl_applies_supersedes_after_all_imported_rows_are_written() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let old = MemoryEvent::new("Old decision imported after replacement.", "decision").unwrap();
        let mut new = MemoryEvent::new("New decision imported before old.", "decision").unwrap();
        new.supersedes = vec![old.id.clone()];
        let out_of_order_jsonl = encode_jsonl(&[new.clone(), old.clone()], false).unwrap();

        let report = store
            .import_jsonl(&out_of_order_jsonl, false, false)
            .unwrap();

        assert_eq!(report.inserted_count, 2);
        assert_eq!(
            store.get(&old.id).unwrap().unwrap().superseded_by,
            Some(new.id.clone())
        );
        let active_ids: Vec<_> = store
            .list_all(false)
            .unwrap()
            .into_iter()
            .map(|event| event.id)
            .collect();
        assert_eq!(active_ids, vec![new.id]);
    }

    #[test]
    fn import_rolls_back_all_rows_when_operation_namespace_conflicts() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut existing = MemoryEvent::new("Existing operation claimant.", "lesson").unwrap();
        existing.project = Some("core".to_string());
        existing.workflow_id = Some("workflow-1".to_string());
        existing.agent_profile = Some("agent-a".to_string());
        existing.operation_id = Some("operation-1".to_string());
        store.put(&existing).unwrap();
        let new_event = MemoryEvent::new("This import must roll back.", "lesson").unwrap();
        let mut conflict = existing.clone();
        conflict.id = "mem_import_operation_conflict".to_string();
        conflict.summary = "Conflicting imported operation.".to_string();
        let jsonl = encode_jsonl(&[new_event.clone(), conflict.clone()], false).unwrap();

        assert!(store.import_jsonl(&jsonl, false, false).is_err());

        assert!(store.get(&new_event.id).unwrap().is_none());
        assert!(store.get(&conflict.id).unwrap().is_none());
        assert_eq!(
            store.get(&existing.id).unwrap().unwrap().summary,
            "Existing operation claimant."
        );
    }

    #[test]
    fn import_cannot_bypass_redacted_operation_claim() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut redacted = MemoryEvent::new("Original operation payload.", "lesson").unwrap();
        redacted.project = Some("core".to_string());
        redacted.workflow_id = Some("workflow-1".to_string());
        redacted.agent_profile = Some("agent-a".to_string());
        redacted.operation_id = Some("operation-1".to_string());
        store.put(&redacted).unwrap();
        store.redact(&redacted.id).unwrap();

        let first = MemoryEvent::new("Earlier import row must roll back.", "lesson").unwrap();
        let mut retry = redacted.clone();
        retry.id = "mem_import_retry_after_redaction".to_string();
        let jsonl = encode_jsonl(&[first.clone(), retry.clone()], false).unwrap();

        assert!(store.import_jsonl(&jsonl, false, false).is_err());

        assert!(store.get(&first.id).unwrap().is_none());
        assert!(store.get(&retry.id).unwrap().is_none());
        assert_eq!(
            store.get(&redacted.id).unwrap().unwrap().summary,
            "[REDACTED]"
        );
    }

    #[test]
    fn audit_uses_all_rows_and_does_not_mutate_storage() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut old = MemoryEvent::new("Old decision.", "decision").unwrap();
        old.superseded_by = Some("mem_missing".to_string());
        let mut sensitive = MemoryEvent::new("Private diagnosis audit.", "lesson").unwrap();
        sensitive.sensitivity = "health".to_string();
        store.put(&old).unwrap();
        store.put(&sensitive).unwrap();

        let before = store.list_all(true).unwrap();
        let report = store.audit("all").unwrap();
        let after = store.list_all(true).unwrap();

        assert_eq!(before, after);
        assert_eq!(report.memory_count, 2);
        assert!(report
            .findings
            .iter()
            .any(|finding| finding.audit_type == "sensitive"));
        assert!(report
            .findings
            .iter()
            .any(|finding| finding.audit_type == "supersession"));
    }

    #[test]
    fn audit_rejects_unknown_type() {
        let dir = tempdir().unwrap();
        let store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let err = store.audit("unknown").unwrap_err().to_string();

        assert!(err.contains("unsupported audit_type"));
    }

    #[test]
    fn consolidation_dry_run_writes_nothing() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut event = MemoryEvent::new("Use deterministic consolidation.", "decision").unwrap();
        event.project = Some("core".to_string());
        store.put(&event).unwrap();
        let request = ConsolidationRequest {
            period_type: tree_ring_memory_core::ConsolidationPeriod::Manual,
            period_key: Some("manual-test".to_string()),
            project: Some("core".to_string()),
            agent_profile: None,
            workflow_id: None,
            session_id: None,
            dry_run: true,
            force: false,
        };

        let report = store.consolidate(&request).unwrap();
        let rows: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM memories", [], |row| row.get(0))
            .unwrap();
        let records: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM consolidations", [], |row| row.get(0))
            .unwrap();

        assert_eq!(report.status, "dry_run");
        assert_eq!(report.candidate_count, 1);
        assert_eq!(rows, 1);
        assert_eq!(records, 0);
    }

    #[test]
    fn consolidation_empty_writes_no_rows_or_records() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let request = ConsolidationRequest {
            period_type: tree_ring_memory_core::ConsolidationPeriod::Manual,
            period_key: Some("manual-empty".to_string()),
            project: Some("core".to_string()),
            agent_profile: None,
            workflow_id: None,
            session_id: None,
            dry_run: false,
            force: false,
        };

        let report = store.consolidate(&request).unwrap();
        let rows: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM memories", [], |row| row.get(0))
            .unwrap();
        let records: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM consolidations", [], |row| row.get(0))
            .unwrap();

        assert_eq!(report.status, "empty");
        assert_eq!(report.candidate_count, 0);
        assert_eq!(rows, 0);
        assert_eq!(records, 0);
    }

    #[test]
    fn consolidation_is_idempotent_for_same_source_set() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut event = MemoryEvent::new("Use deterministic consolidation.", "decision").unwrap();
        event.project = Some("core".to_string());
        store.put(&event).unwrap();
        let request = ConsolidationRequest {
            period_type: tree_ring_memory_core::ConsolidationPeriod::Manual,
            period_key: Some("manual-test".to_string()),
            project: Some("core".to_string()),
            agent_profile: None,
            workflow_id: None,
            session_id: None,
            dry_run: false,
            force: false,
        };

        let first = store.consolidate(&request).unwrap();
        let second = store.consolidate(&request).unwrap();
        let records: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM consolidations", [], |row| row.get(0))
            .unwrap();

        assert_eq!(first.status, "created");
        assert_eq!(second.status, "unchanged");
        assert_eq!(second.output_memory_ids, first.output_memory_ids);
        assert!(second.outputs.is_empty());
        assert_eq!(records, 1);
    }

    #[test]
    fn concurrent_consolidation_claim_creates_one_record_and_output_set() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut setup = SQLiteMemoryStore::open(&db_path).unwrap();
        let mut event =
            MemoryEvent::new("Consolidate this source exactly once.", "decision").unwrap();
        event.project = Some("core".to_string());
        setup.put(&event).unwrap();
        drop(setup);

        let mut request = ConsolidationRequest::new("manual").unwrap();
        request.period_key = Some("manual-concurrent".to_string());
        request.project = Some("core".to_string());
        let barrier = Arc::new(Barrier::new(3));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let db_path = db_path.clone();
                let request = request.clone();
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    let mut store = SQLiteMemoryStore::open(db_path).unwrap();
                    barrier.wait();
                    store.consolidate(&request).unwrap()
                })
            })
            .collect();

        barrier.wait();
        let reports: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();

        assert_eq!(
            reports
                .iter()
                .filter(|report| report.status == "created")
                .count(),
            1
        );
        assert_eq!(
            reports
                .iter()
                .filter(|report| report.status == "unchanged")
                .count(),
            1
        );
        assert_eq!(reports[0].output_memory_ids, reports[1].output_memory_ids);
        let store = SQLiteMemoryStore::open(&db_path).unwrap();
        let records: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM consolidations", [], |row| row.get(0))
            .unwrap();
        let rows: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM memories", [], |row| row.get(0))
            .unwrap();
        assert_eq!(records, 1);
        assert_eq!(rows as usize, 1 + reports[0].output_memory_ids.len());
    }

    #[test]
    fn consolidation_reloads_sources_after_waiting_for_concurrent_redaction() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut writer = SQLiteMemoryStore::open(&db_path).unwrap();
        let mut event =
            MemoryEvent::new("Source being redacted before consolidation.", "lesson").unwrap();
        event.project = Some("core".to_string());
        event.tags = vec!["stale_sensitive_marker".to_string()];
        writer.put(&event).unwrap();
        let mut consolidator = SQLiteMemoryStore::open(&db_path).unwrap();
        let mut request = ConsolidationRequest::new("manual").unwrap();
        request.period_key = Some("manual-redaction-race".to_string());
        request.project = Some("core".to_string());

        let transaction = writer
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        write::redact_in_transaction(&transaction, &event.id).unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            started_tx.send(()).unwrap();
            consolidator.consolidate(&request).unwrap()
        });
        started_rx.recv().unwrap();
        thread::sleep(std::time::Duration::from_millis(100));
        transaction.commit().unwrap();

        let report = handle.join().unwrap();
        let store = SQLiteMemoryStore::open(&db_path).unwrap();
        for output_id in report.output_memory_ids {
            let output = store.get(&output_id).unwrap().unwrap();
            assert!(!output
                .tags
                .iter()
                .any(|tag| tag == "stale_sensitive_marker"));
            assert!(!serde_json::to_string(&output)
                .unwrap()
                .contains("stale_sensitive_marker"));
        }
    }

    #[test]
    fn forced_consolidation_supersedes_prior_summary() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut event = MemoryEvent::new("Use deterministic consolidation.", "decision").unwrap();
        event.project = Some("core".to_string());
        store.put(&event).unwrap();
        let mut request = ConsolidationRequest {
            period_type: tree_ring_memory_core::ConsolidationPeriod::Manual,
            period_key: Some("manual-test".to_string()),
            project: Some("core".to_string()),
            agent_profile: None,
            workflow_id: None,
            session_id: None,
            dry_run: false,
            force: false,
        };
        let first = store.consolidate(&request).unwrap();
        request.force = true;

        let second = store.consolidate(&request).unwrap();
        let old = store.get(&first.output_memory_ids[0]).unwrap().unwrap();
        let records: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM consolidations", [], |row| row.get(0))
            .unwrap();

        assert_eq!(second.status, "created");
        assert_eq!(
            old.superseded_by.as_deref(),
            Some(second.output_memory_ids[0].as_str())
        );
        assert_eq!(records, 2);
    }

    #[test]
    fn forced_consolidation_supersedes_prior_summary_when_source_set_changes() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut first_event =
            MemoryEvent::new("Use deterministic consolidation.", "decision").unwrap();
        first_event.project = Some("core".to_string());
        store.put(&first_event).unwrap();
        let mut request = ConsolidationRequest {
            period_type: tree_ring_memory_core::ConsolidationPeriod::Manual,
            period_key: Some("manual-test".to_string()),
            project: Some("core".to_string()),
            agent_profile: None,
            workflow_id: None,
            session_id: None,
            dry_run: false,
            force: false,
        };
        let first = store.consolidate(&request).unwrap();

        let mut second_event = MemoryEvent::new(
            "Keep forced consolidation replacing old summaries.",
            "decision",
        )
        .unwrap();
        second_event.project = Some("core".to_string());
        store.put(&second_event).unwrap();
        request.force = true;

        let second = store.consolidate(&request).unwrap();
        let old = store.get(&first.output_memory_ids[0]).unwrap().unwrap();

        assert_eq!(second.status, "created");
        assert_eq!(
            old.superseded_by.as_deref(),
            Some(second.output_memory_ids[0].as_str())
        );
        assert!(second.source_memory_ids.contains(&first_event.id));
        assert!(second.source_memory_ids.contains(&second_event.id));
    }

    #[test]
    fn forced_consolidation_does_not_supersede_other_project_outputs() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut project_a = MemoryEvent::new("Project A decision.", "decision").unwrap();
        project_a.project = Some("project-a".to_string());
        let mut project_b = MemoryEvent::new("Project B decision.", "decision").unwrap();
        project_b.project = Some("project-b".to_string());
        store.put(&project_a).unwrap();
        store.put(&project_b).unwrap();
        let mut request_a = ConsolidationRequest::new("manual").unwrap();
        request_a.period_key = Some("manual-project-isolation".to_string());
        request_a.project = Some("project-a".to_string());
        let mut request_b = request_a.clone();
        request_b.project = Some("project-b".to_string());
        let first_a = store.consolidate(&request_a).unwrap();
        let first_b = store.consolidate(&request_b).unwrap();

        request_a.force = true;
        let second_a = store.consolidate(&request_a).unwrap();

        let old_a = store.get(&first_a.output_memory_ids[0]).unwrap().unwrap();
        let old_b = store.get(&first_b.output_memory_ids[0]).unwrap().unwrap();
        assert_eq!(
            old_a.superseded_by.as_deref(),
            Some(second_a.output_memory_ids[0].as_str())
        );
        assert!(old_b.superseded_by.is_none());
    }

    #[test]
    fn forced_consolidation_does_not_supersede_other_workflow_outputs() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut workflow_a = MemoryEvent::new("Workflow A decision.", "decision").unwrap();
        workflow_a.project = Some("core".to_string());
        workflow_a.scope = "workflow".to_string();
        workflow_a.workflow_id = Some("workflow-a".to_string());
        let mut workflow_b = MemoryEvent::new("Workflow B decision.", "decision").unwrap();
        workflow_b.project = Some("core".to_string());
        workflow_b.scope = "workflow".to_string();
        workflow_b.workflow_id = Some("workflow-b".to_string());
        store.put(&workflow_a).unwrap();
        store.put(&workflow_b).unwrap();
        let mut request_a = ConsolidationRequest::new("manual").unwrap();
        request_a.period_key = Some("manual-workflow-isolation".to_string());
        request_a.project = Some("core".to_string());
        request_a.workflow_id = Some("workflow-a".to_string());
        let mut request_b = request_a.clone();
        request_b.workflow_id = Some("workflow-b".to_string());
        let first_a = store.consolidate(&request_a).unwrap();
        let first_b = store.consolidate(&request_b).unwrap();

        request_a.force = true;
        let second_a = store.consolidate(&request_a).unwrap();

        let old_a = store.get(&first_a.output_memory_ids[0]).unwrap().unwrap();
        let old_b = store.get(&first_b.output_memory_ids[0]).unwrap().unwrap();
        assert_eq!(
            old_a.superseded_by.as_deref(),
            Some(second_a.output_memory_ids[0].as_str())
        );
        assert!(old_b.superseded_by.is_none());
    }

    #[test]
    fn forced_consolidation_maps_multiple_prior_outputs_to_matching_new_outputs() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut decision =
            MemoryEvent::new("Use deterministic consolidation.", "decision").unwrap();
        decision.project = Some("core".to_string());
        let mut lesson = MemoryEvent::new("Keep source-linked summaries.", "lesson").unwrap();
        lesson.project = Some("core".to_string());
        store.put(&decision).unwrap();
        store.put(&lesson).unwrap();
        let mut request = ConsolidationRequest {
            period_type: tree_ring_memory_core::ConsolidationPeriod::Manual,
            period_key: Some("manual-multi-output".to_string()),
            project: Some("core".to_string()),
            agent_profile: None,
            workflow_id: None,
            session_id: None,
            dry_run: false,
            force: false,
        };
        let first = store.consolidate(&request).unwrap();
        let output_id_for_source = |report: &ConsolidationReport, source_id: &str| {
            report
                .outputs
                .iter()
                .find(|output| {
                    output
                        .memory
                        .links
                        .iter()
                        .any(|link| link.link_type == "memory" && link.target == source_id)
                })
                .map(|output| output.memory.id.clone())
                .unwrap()
        };
        let old_decision_output_id = output_id_for_source(&first, &decision.id);
        let old_lesson_output_id = output_id_for_source(&first, &lesson.id);
        request.force = true;

        let second = store.consolidate(&request).unwrap();
        let new_decision_output_id = output_id_for_source(&second, &decision.id);
        let new_lesson_output_id = output_id_for_source(&second, &lesson.id);
        let old_decision_output = store.get(&old_decision_output_id).unwrap().unwrap();
        let old_lesson_output = store.get(&old_lesson_output_id).unwrap().unwrap();

        assert_eq!(second.status, "created");
        assert_eq!(
            old_decision_output.superseded_by.as_deref(),
            Some(new_decision_output_id.as_str())
        );
        assert_eq!(
            old_lesson_output.superseded_by.as_deref(),
            Some(new_lesson_output_id.as_str())
        );
        assert_ne!(new_decision_output_id, new_lesson_output_id);
    }

    #[test]
    fn consolidation_summarizes_sensitive_without_payload_leakage() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut event = MemoryEvent::new("Private diagnosis payload.", "lesson").unwrap();
        event.project = Some("core".to_string());
        event.sensitivity = "health".to_string();
        store.put(&event).unwrap();
        let request = ConsolidationRequest {
            period_type: tree_ring_memory_core::ConsolidationPeriod::Manual,
            period_key: Some("manual-sensitive".to_string()),
            project: Some("core".to_string()),
            agent_profile: None,
            workflow_id: None,
            session_id: None,
            dry_run: false,
            force: false,
        };

        let report = store.consolidate(&request).unwrap();
        let output = store.get(&report.output_memory_ids[0]).unwrap().unwrap();

        assert_eq!(output.sensitivity, "private");
        assert!(output.review.needs_review);
        assert!(!output.summary.contains("diagnosis"));
        assert!(!output.details.contains("diagnosis"));
    }

    #[test]
    fn maintenance_dry_run_reports_expired_and_secret_without_mutating() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let expired = expired_maintenance_memory("Temporary cache", "ephemeral", "cambium");
        let mut secret = MemoryEvent::new("Secret-like memory", "lesson").unwrap();
        secret.details = "Use sk-proj-abcdefghijklmnopqrstuvwxyz1234567890".to_string();
        store.put(&expired).unwrap();
        put_legacy_event_unchecked_for_testing(&mut store, &secret);

        let report = store.maintain(&MaintenanceRequest::default()).unwrap();

        assert_eq!(report.status, "planned");
        assert_eq!(report.planned_action_count, 2);
        assert_eq!(report.applied_action_count, 0);
        assert_action_type(&report, &expired.id, MaintenanceActionType::DeleteExpired);
        assert_action_type(&report, &secret.id, MaintenanceActionType::RedactSecret);
        assert!(store.get(&expired.id).unwrap().is_some());
        assert_eq!(
            store.get(&secret.id).unwrap().unwrap().summary,
            "Secret-like memory"
        );
    }

    #[test]
    fn maintenance_apply_expired_deletes_eligible_and_preserves_protected() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let expired = expired_maintenance_memory("Temporary cache", "ephemeral", "cambium");
        let protected = expired_maintenance_memory("Protected scar", "ephemeral", "scar");
        store.put(&expired).unwrap();
        store.put(&protected).unwrap();

        let report = store
            .maintain(&MaintenanceRequest {
                dry_run: false,
                apply_expired: true,
                ..MaintenanceRequest::default()
            })
            .unwrap();

        assert_eq!(report.status, "planned");
        assert_eq!(report.applied_action_count, 1);
        assert!(store.get(&expired.id).unwrap().is_none());
        assert!(store.get(&protected.id).unwrap().is_some());
        let protected_action = report
            .actions
            .iter()
            .find(|action| action.memory_id == protected.id)
            .unwrap();
        assert_eq!(
            protected_action.action_type,
            MaintenanceActionType::ReviewExpiredProtected
        );
        assert!(!protected_action.applied);
    }

    #[test]
    fn maintenance_replans_after_waiting_for_concurrent_writer() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        let mut writer = SQLiteMemoryStore::open(&db_path).unwrap();
        let mut maintainer = SQLiteMemoryStore::open(&db_path).unwrap();
        let expired =
            expired_maintenance_memory("Concurrent expired cache", "ephemeral", "cambium");
        let transaction = writer
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        write::put_in_transaction(&transaction, &expired).unwrap();
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let handle = thread::spawn(move || {
            started_tx.send(()).unwrap();
            maintainer
                .maintain(&MaintenanceRequest {
                    dry_run: false,
                    apply_expired: true,
                    ..MaintenanceRequest::default()
                })
                .unwrap()
        });
        started_rx.recv().unwrap();
        thread::sleep(std::time::Duration::from_millis(100));
        transaction.commit().unwrap();

        let report = handle.join().unwrap();
        let store = SQLiteMemoryStore::open(&db_path).unwrap();
        assert_eq!(report.applied_action_count, 1);
        assert!(store.get(&expired.id).unwrap().is_none());
    }

    #[test]
    fn maintenance_apply_secret_redactions_redacts_secret_like_memory() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let raw_secret = "sk-proj-abcdefghijklmnopqrstuvwxyz1234567890";
        let mut event = MemoryEvent::new("Secret-like memory", "lesson").unwrap();
        event.details = format!("Use {raw_secret}");
        put_legacy_event_unchecked_for_testing(&mut store, &event);

        let report = store
            .maintain(&MaintenanceRequest {
                dry_run: false,
                apply_secret_redactions: true,
                ..MaintenanceRequest::default()
            })
            .unwrap();

        let redacted = store.get(&event.id).unwrap().unwrap();
        assert_eq!(report.status, "applied");
        assert_eq!(report.applied_action_count, 1);
        assert_eq!(redacted.summary, "[REDACTED]");
        assert!(!serde_json::to_string(&redacted)
            .unwrap()
            .contains(raw_secret));
        assert!(store.search_text(raw_secret, true).unwrap().is_empty());
    }

    #[test]
    fn maintenance_detects_and_repairs_fts_drift() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let event = MemoryEvent::new("Repair missing FTS row.", "lesson").unwrap();
        store.put(&event).unwrap();
        store
            .connection_for_testing()
            .execute("DELETE FROM memory_fts WHERE id = ?", params![&event.id])
            .unwrap();
        store
            .connection_for_testing()
            .execute(
                "INSERT INTO memory_fts (id, summary, details, tags, source_ref) VALUES (?, ?, ?, ?, ?)",
                params!["mem_orphan", "orphan", "", "", ""],
            )
            .unwrap();

        let dry_run = store.maintain(&MaintenanceRequest::default()).unwrap();
        assert_eq!(dry_run.status, "planned");
        assert_eq!(dry_run.fts.missing_fts_rows, 1);
        assert_eq!(dry_run.fts.orphan_fts_rows, 1);

        let repaired = store
            .maintain(&MaintenanceRequest {
                dry_run: false,
                repair_fts: true,
                ..MaintenanceRequest::default()
            })
            .unwrap();

        assert_eq!(repaired.status, "applied");
        assert!(repaired.fts.repaired);
        assert_eq!(repaired.fts.missing_fts_rows, 0);
        assert_eq!(repaired.fts.orphan_fts_rows, 0);
        assert_eq!(
            store.search_text("Repair missing", false).unwrap()[0].id,
            event.id
        );
    }

    #[test]
    fn maintenance_project_filter_limits_planned_actions() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let mut included = expired_maintenance_memory("UI cache", "ephemeral", "cambium");
        included.project = Some("ui".to_string());
        let mut excluded = expired_maintenance_memory("CLI cache", "ephemeral", "cambium");
        excluded.project = Some("cli".to_string());
        store.put(&included).unwrap();
        store.put(&excluded).unwrap();

        let report = store
            .maintain(&MaintenanceRequest {
                project: Some("ui".to_string()),
                ..MaintenanceRequest::default()
            })
            .unwrap();

        assert_eq!(report.memory_count, 1);
        assert_eq!(report.planned_action_count, 1);
        assert_eq!(report.actions[0].memory_id, included.id);
    }

    #[test]
    fn fts_rows_match_memory_rows_after_mutations() {
        let dir = tempdir().unwrap();
        let mut store = SQLiteMemoryStore::open(dir.path().join("memory.sqlite")).unwrap();
        let old = MemoryEvent::new("Use polling.", "decision").unwrap();
        let mut new = MemoryEvent::new("Use snapshot invalidation.", "decision").unwrap();
        new.supersedes = vec![old.id.clone()];
        store.put(&old).unwrap();
        store.put(&new).unwrap();
        store.supersede(&old.id, &new.id).unwrap();
        store.redact(&old.id).unwrap();
        store.delete(&new.id).unwrap();

        let mismatch_count: i64 = store
            .connection_for_testing()
            .query_row(
                r#"
                SELECT
                  (SELECT count(*) FROM memories LEFT JOIN memory_fts ON memories.id = memory_fts.id WHERE memory_fts.id IS NULL)
                  +
                  (SELECT count(*) FROM memory_fts LEFT JOIN memories ON memories.id = memory_fts.id WHERE memories.id IS NULL)
                "#,
                [],
                |row| row.get(0),
            )
            .unwrap();

        assert_eq!(mismatch_count, 0);
    }

    #[test]
    fn concurrent_writers_do_not_orphan_fts_rows() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("memory.sqlite");
        SQLiteMemoryStore::open(&db_path).unwrap();

        let handles: Vec<_> = (0..4)
            .map(|worker_id| {
                let db_path = db_path.clone();
                thread::spawn(move || {
                    let mut store = SQLiteMemoryStore::open(db_path).unwrap();
                    for index in 0..20 {
                        let mut event = MemoryEvent::new(
                            format!("Concurrent memory {worker_id}-{index}"),
                            "lesson",
                        )
                        .unwrap();
                        event.project = Some("concurrency".to_string());
                        store.put(&event).unwrap();
                    }
                })
            })
            .collect();

        for handle in handles {
            handle.join().unwrap();
        }

        let store = SQLiteMemoryStore::open(&db_path).unwrap();
        let memory_count: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM memories", [], |row| row.get(0))
            .unwrap();
        let fts_count: i64 = store
            .connection_for_testing()
            .query_row("SELECT count(*) FROM memory_fts", [], |row| row.get(0))
            .unwrap();

        assert_eq!(memory_count, 80);
        assert_eq!(fts_count, 80);
    }

    fn assert_authorization_denied<T>(result: TreeRingResult<T>) {
        assert!(matches!(result, Err(TreeRingError::AuthorizationDenied(_))));
    }

    type ConsolidationSnapshotRow = (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
    );

    #[derive(Debug, PartialEq, Eq)]
    struct StorageSnapshot {
        memories: Vec<(String, String)>,
        fts: Vec<(String, String, String, String, String)>,
        operation_claims: Vec<(Vec<u8>, String)>,
        redaction_tombstones: Vec<String>,
        consolidations: Vec<ConsolidationSnapshotRow>,
    }

    fn storage_snapshot(connection: &Connection) -> StorageSnapshot {
        let memories = {
            let mut statement = connection
                .prepare("SELECT id, raw_json FROM memories ORDER BY id")
                .unwrap();
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let fts = {
            let mut statement = connection
                .prepare(
                    "SELECT id, summary, details, tags, source_ref FROM memory_fts ORDER BY id",
                )
                .unwrap();
            statement
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let operation_claims = {
            let mut statement = connection
                .prepare(
                    "SELECT namespace_hash, memory_id FROM operation_claims ORDER BY memory_id",
                )
                .unwrap();
            statement
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let redaction_tombstones = {
            let mut statement = connection
                .prepare("SELECT memory_id FROM redaction_tombstones ORDER BY memory_id")
                .unwrap();
            statement
                .query_map([], |row| row.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let consolidations = {
            let mut statement = connection
                .prepare(
                    r#"
                    SELECT id, created_at, period_type, period_key,
                           source_memory_ids_json, output_memory_ids_json, status, notes
                    FROM consolidations
                    ORDER BY id
                    "#,
                )
                .unwrap();
            statement
                .query_map([], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                    ))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        StorageSnapshot {
            memories,
            fts,
            operation_claims,
            redaction_tombstones,
            consolidations,
        }
    }

    fn expired_maintenance_memory(summary: &str, retention: &str, ring: &str) -> MemoryEvent {
        let mut event = MemoryEvent::new(summary, "lesson").unwrap();
        event.retention = retention.to_string();
        event.ring = ring.to_string();
        event.expires_at = Some("2000-01-01T00:00:00Z".to_string());
        event
    }

    fn put_legacy_event_unchecked_for_testing(store: &mut SQLiteMemoryStore, event: &MemoryEvent) {
        let transaction = store
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        {
            let mut insert_memory = transaction.prepare(write::UPSERT_MEMORY_SQL).unwrap();
            let mut delete_fts = transaction
                .prepare("DELETE FROM memory_fts WHERE id = ?")
                .unwrap();
            let mut insert_fts = transaction
                .prepare(
                    "INSERT INTO memory_fts (id, summary, details, tags, source_ref) VALUES (?, ?, ?, ?, ?)",
                )
                .unwrap();
            write::put_with_statements(event, &mut insert_memory, &mut delete_fts, &mut insert_fts)
                .unwrap();
        }
        transaction.commit().unwrap();
    }

    fn create_legacy_database(path: &Path) {
        let legacy = Connection::open(path).unwrap();
        legacy
            .execute_batch(
                r#"
                CREATE TABLE memories (
                  id TEXT PRIMARY KEY,
                  created_at TEXT NOT NULL,
                  updated_at TEXT NOT NULL,
                  project TEXT,
                  agent_profile TEXT,
                  scope TEXT NOT NULL,
                  ring TEXT NOT NULL,
                  event_type TEXT NOT NULL,
                  summary TEXT NOT NULL,
                  details TEXT NOT NULL,
                  source_json TEXT NOT NULL,
                  tags_json TEXT NOT NULL,
                  salience REAL NOT NULL,
                  confidence REAL NOT NULL,
                  sensitivity TEXT NOT NULL,
                  retention TEXT NOT NULL,
                  expires_at TEXT,
                  supersedes_json TEXT NOT NULL,
                  superseded_by TEXT,
                  links_json TEXT NOT NULL,
                  review_json TEXT NOT NULL,
                  raw_json TEXT NOT NULL
                );
                "#,
            )
            .unwrap();
    }

    fn insert_legacy_event(path: &Path, event: &MemoryEvent) {
        let legacy = Connection::open(path).unwrap();
        legacy
            .execute(
                r#"
                INSERT INTO memories (
                  id, created_at, updated_at, project, agent_profile, scope, ring,
                  event_type, summary, details, source_json, tags_json, salience,
                  confidence, sensitivity, retention, expires_at, supersedes_json,
                  superseded_by, links_json, review_json, raw_json
                ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                "#,
                params![
                    &event.id,
                    &event.created_at,
                    &event.updated_at,
                    event.project.as_deref(),
                    event.agent_profile.as_deref(),
                    &event.scope,
                    &event.ring,
                    &event.event_type,
                    &event.summary,
                    &event.details,
                    serde_json::to_string(&event.source).unwrap(),
                    serde_json::to_string(&event.tags).unwrap(),
                    event.salience,
                    event.confidence,
                    &event.sensitivity,
                    &event.retention,
                    event.expires_at.as_deref(),
                    serde_json::to_string(&event.supersedes).unwrap(),
                    event.superseded_by.as_deref(),
                    serde_json::to_string(&event.links).unwrap(),
                    serde_json::to_string(&event.review).unwrap(),
                    serde_json::to_string(event).unwrap(),
                ],
            )
            .unwrap();
    }

    fn assert_action_type(
        report: &MaintenanceReport,
        memory_id: &str,
        action_type: MaintenanceActionType,
    ) {
        assert!(report
            .actions
            .iter()
            .any(|action| action.memory_id == memory_id && action.action_type == action_type));
    }
}
