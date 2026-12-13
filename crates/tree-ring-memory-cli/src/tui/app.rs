use std::path::{Component, Path, PathBuf};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use tree_ring_memory_core::{ConsolidationRequest, MemoryEvent};
use tree_ring_memory_sqlite::{MemoryRetriever, RecallResult, SQLiteMemoryStore, WriteContext};

use crate::actions::adapters::{apply_dox_preview, sync_dox, DoxSyncActionRequest};
use crate::actions::export_import::{export_jsonl, ExportActionRequest};
use crate::actions::integrations::{
    scan as scan_integrations_action, status_for_scan, IntegrationScanRequest,
    IntegrationStatusActionReport, IntegrationStatusRequest,
};
use crate::actions::remember::{remember, RememberRequest};
use crate::evidence::{certification_dir_for_project, load_snapshot, EvidenceSnapshot};
use tree_ring_memory_cli::activation::adapters::IntegrationScanReport;

use super::actions::{ActionKind, PendingAction};
use super::input::{parse_slash_command, SlashCommand};
use super::model::DashboardStats;
use super::store_watch::StoreWatcher;
use super::stream::{EventStreamReader, LiveEvent};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMode {
    Default,
    Exploded,
    Command,
    Search,
    Stream,
    Watch,
    Integrations,
    Evidence,
    Detail,
    Help,
}

pub struct App {
    root: PathBuf,
    launch_root: PathBuf,
    agent_profile: Option<String>,
    pub store: SQLiteMemoryStore,
    watcher: StoreWatcher,
    pub dashboard: DashboardStats,
    pub memories: Vec<MemoryEvent>,
    pub results: Vec<RecallResult>,
    pub selected_result: usize,
    pub selected_ring: usize,
    pub mode: AppMode,
    pub command_buffer: String,
    pub search_query: String,
    pub include_sensitive: bool,
    pub include_superseded: bool,
    pub pending_action: Option<PendingAction>,
    pub status: String,
    pub live_events: Vec<LiveEvent>,
    pub integration_report: Option<IntegrationScanReport>,
    pub integration_status: Option<IntegrationStatusActionReport>,
    pub project_health: Result<Option<tree_ring_memory_sqlite::StoreHealth>, String>,
    pub selected_integration: usize,
    pub detail_offset: std::cell::Cell<u16>,
    pub evidence_snapshot: Option<EvidenceSnapshot>,
    event_stream: Option<EventStreamReader>,
    pub tick: u64,
    pub should_quit: bool,
}

impl App {
    #[cfg(test)]
    pub fn new(root: PathBuf, event_stream_path: Option<PathBuf>) -> Result<Self, String> {
        let db_path = root.join("memory.sqlite");
        let store = SQLiteMemoryStore::open(&db_path).map_err(|err| err.to_string())?;
        Self::from_store(
            root,
            event_stream_path,
            store,
            None,
            std::env::current_dir().map_err(|error| error.to_string())?,
        )
    }

    pub fn new_with_context(
        root: PathBuf,
        event_stream_path: Option<PathBuf>,
        context: WriteContext,
        agent_profile: Option<String>,
    ) -> Result<Self, String> {
        let db_path = root.join("memory.sqlite");
        let store = SQLiteMemoryStore::open_with_context(&db_path, context)
            .map_err(|err| err.to_string())?;
        Self::from_store(
            root,
            event_stream_path,
            store,
            agent_profile,
            std::env::current_dir().map_err(|error| error.to_string())?,
        )
    }

    fn from_store(
        root: PathBuf,
        event_stream_path: Option<PathBuf>,
        store: SQLiteMemoryStore,
        agent_profile: Option<String>,
        launch_root: PathBuf,
    ) -> Result<Self, String> {
        let db_path = root.join("memory.sqlite");
        let mut app = Self {
            root,
            launch_root,
            agent_profile,
            store,
            watcher: StoreWatcher::new(),
            dashboard: DashboardStats::empty(),
            memories: Vec::new(),
            results: Vec::new(),
            selected_result: 0,
            selected_ring: 0,
            mode: AppMode::Default,
            command_buffer: String::new(),
            search_query: String::new(),
            include_sensitive: false,
            include_superseded: false,
            pending_action: None,
            status: format!("Store {}", db_path.display()),
            live_events: Vec::new(),
            integration_report: None,
            integration_status: None,
            project_health: Ok(None),
            selected_integration: 0,
            detail_offset: std::cell::Cell::new(0),
            evidence_snapshot: None,
            event_stream: event_stream_path.map(EventStreamReader::new),
            tick: 0,
            should_quit: false,
        };
        app.refresh_store()?;
        Ok(app)
    }

    pub fn tick(&mut self) -> Result<(), String> {
        self.tick = self.tick.wrapping_add(1);
        self.dashboard.decay_pulses();
        if self.watcher.needs_refresh(&self.store)? {
            self.refresh_store()?;
        }
        self.read_stream_events()?;
        Ok(())
    }

    pub fn refresh_store(&mut self) -> Result<(), String> {
        let selected = self.selected_memory().map(|m| m.id.clone());
        let snapshot =
            self.watcher
                .refresh(&self.store, self.include_superseded, self.include_sensitive)?;
        self.dashboard = snapshot.dashboard;
        self.memories = snapshot.memories;
        if !self.search_query.trim().is_empty() {
            self.run_search()?;
        }
        if let Some(id) = selected {
            let index = if self.search_query.trim().is_empty() {
                self.memories.iter().position(|m| m.id == id)
            } else {
                self.results.iter().position(|r| r.memory.id == id)
            };
            if let Some(index) = index {
                self.selected_result = index;
            } else {
                self.detail_offset.set(0);
                if self.mode == AppMode::Detail {
                    self.mode = AppMode::Default;
                }
            }
        }
        self.clamp_selection();
        Ok(())
    }

    pub fn read_stream_events(&mut self) -> Result<(), String> {
        let Some(stream) = &mut self.event_stream else {
            return Ok(());
        };
        for event in stream.read_new_events()? {
            if let Some(ring) = event.ring.as_deref() {
                self.dashboard.pulse_ring(ring, 1.0);
            }
            self.status = format!("event: {}", event.safe_label());
            self.live_events.push(event);
        }
        if self.live_events.len() > 8 {
            let trim = self.live_events.len() - 8;
            self.live_events.drain(0..trim);
        }
        Ok(())
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> Result<(), String> {
        if key.kind == ratatui::crossterm::event::KeyEventKind::Release {
            return Ok(());
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return Ok(());
        }

        if self.pending_action.is_some() {
            return self.handle_pending_key(key);
        }
        match self.mode {
            AppMode::Command => self.handle_command_key(key),
            AppMode::Search => self.handle_search_key(key),
            _ => self.handle_navigation_key(key),
        }
    }

    fn handle_pending_key(&mut self, key: KeyEvent) -> Result<(), String> {
        if let Some(PendingAction {
            kind:
                ActionKind::SyncDox {
                    preview,
                    selected_candidate,
                    preview_scroll,
                },
            ..
        }) = self.pending_action.as_mut()
        {
            let last = preview.events.len().saturating_sub(1);
            match key.code {
                KeyCode::Char('i') => {
                    self.include_sensitive = !self.include_sensitive;
                    preview_scroll.set(0);
                    // Cancellation can redraw the cached browse/search view
                    // before the next tick; apply privacy filtering now.
                    self.refresh_store()?;
                    return Ok(());
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *selected_candidate = selected_candidate.saturating_add(1).min(last);
                    preview_scroll.set(0);
                    return Ok(());
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    *selected_candidate = selected_candidate.saturating_sub(1);
                    preview_scroll.set(0);
                    return Ok(());
                }
                KeyCode::PageDown => {
                    preview_scroll.set(preview_scroll.get().saturating_add(8));
                    return Ok(());
                }
                KeyCode::PageUp => {
                    preview_scroll.set(preview_scroll.get().saturating_sub(8));
                    return Ok(());
                }
                KeyCode::Right => {
                    preview_scroll.set(preview_scroll.get().saturating_add(1));
                    return Ok(());
                }
                KeyCode::Left => {
                    preview_scroll.set(preview_scroll.get().saturating_sub(1));
                    return Ok(());
                }
                KeyCode::Home => {
                    *selected_candidate = 0;
                    preview_scroll.set(0);
                    return Ok(());
                }
                KeyCode::End => {
                    *selected_candidate = last;
                    preview_scroll.set(0);
                    return Ok(());
                }
                _ => {}
            }
        }
        match key.code {
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                if let Err(error) = self.confirm_pending_action() {
                    self.status = format!("action failed: {error}");
                }
                Ok(())
            }
            KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                self.pending_action = None;
                self.status = "action cancelled".to_string();
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn handle_command_key(&mut self, key: KeyEvent) -> Result<(), String> {
        match key.code {
            KeyCode::Esc => {
                self.mode = AppMode::Default;
                self.command_buffer.clear();
            }
            KeyCode::Enter => {
                let command = self.command_buffer.clone();
                self.command_buffer.clear();
                self.mode = AppMode::Default;
                if let Err(error) = self.execute_slash_command(&command) {
                    self.status = format!("command failed: {error}");
                }
            }
            KeyCode::Backspace => {
                self.command_buffer.pop();
            }
            KeyCode::Char(character) => self.command_buffer.push(character),
            _ => {}
        }
        Ok(())
    }

    fn handle_search_key(&mut self, key: KeyEvent) -> Result<(), String> {
        match key.code {
            KeyCode::Esc => self.clear_search(),
            KeyCode::Enter => self.mode = AppMode::Default,
            KeyCode::Down => self.move_result(1),
            KeyCode::Up => self.move_result(-1),
            KeyCode::Backspace => {
                self.search_query.pop();
                self.selected_result = 0;
                self.run_search()?;
            }
            KeyCode::Char(character) => {
                self.search_query.push(character);
                self.selected_result = 0;
                self.run_search()?;
            }
            _ => {}
        }
        Ok(())
    }

    fn clear_search(&mut self) {
        self.mode = AppMode::Default;
        self.search_query.clear();
        self.results.clear();
        self.selected_result = 0;
        self.detail_offset.set(0);
    }

    fn is_reading(&self) -> bool {
        matches!(
            self.mode,
            AppMode::Integrations | AppMode::Detail | AppMode::Help
        )
    }

    fn handle_navigation_key(&mut self, key: KeyEvent) -> Result<(), String> {
        match key.code {
            KeyCode::Char('q') => self.should_quit = true,
            KeyCode::Char('/') => {
                self.mode = AppMode::Command;
                self.command_buffer.clear();
            }
            KeyCode::Char('s') => self.mode = AppMode::Search,
            KeyCode::Char('d') => self.show_integrations(),
            KeyCode::Char('?') => {
                self.mode = AppMode::Help;
                self.detail_offset.set(0);
            }
            KeyCode::PageDown if self.is_reading() => self
                .detail_offset
                .set(self.detail_offset.get().saturating_add(5)),
            KeyCode::PageUp if self.is_reading() => self
                .detail_offset
                .set(self.detail_offset.get().saturating_sub(5)),
            KeyCode::Enter if self.mode == AppMode::Integrations => self.show_integrations(),
            KeyCode::Enter if self.is_reading() => self.mode = AppMode::Default,
            KeyCode::Enter if self.selected_memory().is_some() => {
                self.mode = AppMode::Detail;
                self.detail_offset.set(0);
            }
            KeyCode::Char('r') => self.mode = AppMode::Exploded,
            KeyCode::Char('i') => {
                self.include_sensitive = !self.include_sensitive;
                self.status = format!("include sensitive: {}", self.include_sensitive);
                self.refresh_store()?;
            }
            KeyCode::Char('u') => {
                self.include_superseded = !self.include_superseded;
                self.status = format!("include superseded: {}", self.include_superseded);
                self.refresh_store()?;
            }
            KeyCode::Esc if self.mode == AppMode::Default && !self.search_query.is_empty() => {
                self.clear_search()
            }
            KeyCode::Esc => self.mode = AppMode::Default,
            KeyCode::Tab | KeyCode::Right if self.mode == AppMode::Integrations => {
                self.move_result(1)
            }
            KeyCode::BackTab | KeyCode::Left if self.mode == AppMode::Integrations => {
                self.move_result(-1)
            }
            KeyCode::Tab | KeyCode::Right => self.move_ring(1),
            KeyCode::BackTab | KeyCode::Left => self.move_ring(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_result(1),
            KeyCode::Up | KeyCode::Char('k') => self.move_result(-1),
            _ => {}
        }
        Ok(())
    }

    pub fn execute_slash_command(&mut self, input: &str) -> Result<(), String> {
        match parse_slash_command(input) {
            SlashCommand::Help => {
                self.detail_offset.set(0);
                self.mode = AppMode::Help;
            }
            SlashCommand::Rings => self.mode = AppMode::Exploded,
            SlashCommand::Search(query) => {
                self.mode = AppMode::Search;
                if !query.is_empty() {
                    self.selected_result = 0;
                    self.search_query = query;
                    self.run_search()?;
                }
            }
            SlashCommand::Remember(summary) => self.remember_summary(summary)?,
            SlashCommand::Forget => self.pending_for_selected(PendingKind::Delete),
            SlashCommand::Redact => self.pending_for_selected(PendingKind::Redact),
            SlashCommand::Promote => self.pending_for_selected(PendingKind::Promote),
            SlashCommand::Scar => self.pending_for_selected(PendingKind::Scar),
            SlashCommand::Seed => self.pending_for_selected(PendingKind::Seed),
            SlashCommand::Supersede(old_id) => {
                if old_id.is_empty() {
                    self.status = "supersede requires an old memory id".to_string();
                } else if let Some(memory) = self.selected_memory() {
                    self.pending_action = Some(PendingAction::supersede(old_id, memory.id.clone()));
                } else {
                    self.status = "select a replacement memory first".to_string();
                }
            }
            SlashCommand::Consolidate => {
                let request = ConsolidationRequest::new("daily").map_err(|err| err.to_string())?;
                self.pending_action = Some(PendingAction::consolidate(request));
            }
            SlashCommand::Export(target) => self.pending_export(target),
            SlashCommand::Sync => self.preview_dox_sync()?,
            SlashCommand::Integrations => self.show_integrations(),
            SlashCommand::Evidence(argument) => {
                if argument.eq_ignore_ascii_case("refresh") {
                    self.pending_action = Some(PendingAction::refresh_certification(
                        "sh scripts/certify-tree-ring.sh",
                    ));
                } else {
                    self.show_evidence();
                }
            }
            SlashCommand::Stream => {
                self.mode = AppMode::Stream;
                self.status = "showing recent event-stream signals".to_string();
            }
            SlashCommand::Watch => {
                self.mode = AppMode::Watch;
                self.status = "store-watch polling is active".to_string();
            }
            SlashCommand::Unknown(command) => {
                self.status = if command.is_empty() {
                    "type a slash command".to_string()
                } else {
                    format!("unknown command: {command}")
                };
            }
        }
        Ok(())
    }

    fn remember_summary(&mut self, summary: String) -> Result<(), String> {
        if summary.trim().is_empty() {
            self.status = "remember requires a summary".to_string();
            return Ok(());
        }
        let project = tree_ring_memory_cli::activation::local_project_label(&self.root)?;
        let (scope, agent_profile) = match &self.agent_profile {
            Some(agent_profile) => ("agent".to_string(), Some(agent_profile.clone())),
            None if project.is_some() => ("project".to_string(), None),
            None => ("global".to_string(), None),
        };
        let report = remember(
            &mut self.store,
            RememberRequest {
                summary: summary.trim().to_string(),
                event_type: "lesson".to_string(),
                ring: "cambium".to_string(),
                scope,
                project,
                agent_profile,
                workflow_id: None,
                session_id: None,
                operation_id: None,
                source_ref: None,
                tags: Vec::new(),
            },
        )?;
        crate::actions::lifecycle::after_write(&self.store, &report.memory);
        self.status = format!("remembered {}", report.memory.id);
        self.refresh_store()
    }

    fn pending_for_selected(&mut self, kind: PendingKind) {
        let Some(memory) = self.selected_memory() else {
            self.status = "select a memory first".to_string();
            return;
        };
        let summary = memory.summary.clone();
        let id = memory.id.clone();
        let event_type = memory.event_type.clone();
        self.pending_action = Some(match kind {
            PendingKind::Delete => PendingAction::delete(id, summary),
            PendingKind::Redact => PendingAction::redact(id, summary),
            PendingKind::Promote => {
                PendingAction::change_ring(id, summary, "heartwood", &event_type)
            }
            PendingKind::Scar => PendingAction::change_ring(id, summary, "scar", "warning"),
            PendingKind::Seed => PendingAction::change_ring(id, summary, "seed", "hypothesis"),
        });
    }

    fn confirm_pending_action(&mut self) -> Result<(), String> {
        let Some(pending) = self.pending_action.take() else {
            return Ok(());
        };
        match pending.kind {
            ActionKind::Delete => {
                if let Some(memory_id) = pending.memory_id {
                    self.store
                        .delete(&memory_id)
                        .map_err(|err| err.to_string())?;
                    self.status = format!("forgot {memory_id}");
                }
            }
            ActionKind::Redact => {
                if let Some(memory_id) = pending.memory_id {
                    self.store
                        .redact(&memory_id)
                        .map_err(|err| err.to_string())?;
                    self.status = format!("redacted {memory_id}");
                }
            }
            ActionKind::ChangeRing { ring, event_type } => {
                if let Some(memory_id) = pending.memory_id {
                    match self
                        .store
                        .change_ring(&memory_id, &ring, &event_type)
                        .map_err(|err| err.to_string())?
                    {
                        Some(_) => self.status = format!("marked {memory_id} as {ring}"),
                        None => self.status = format!("memory not found: {memory_id}"),
                    }
                }
            }
            ActionKind::Supersede { old_id, new_id } => {
                self.store
                    .supersede_current(&old_id, &new_id)
                    .map_err(|err| err.to_string())?;
                self.status = format!("superseded {old_id} with {new_id}");
            }
            ActionKind::Consolidate { request } => {
                let report = self
                    .store
                    .consolidate(&request)
                    .map_err(|err| err.to_string())?;
                self.status = format!(
                    "consolidation {}: candidates={} outputs={}",
                    report.status,
                    report.candidate_count,
                    report.output_memory_ids.len()
                );
            }
            ActionKind::Export {
                output,
                include_sensitive,
                include_superseded,
            } => {
                if output.exists() {
                    self.status = format!("export refused existing file {}", output.display());
                } else {
                    let report = export_jsonl(
                        &self.store,
                        ExportActionRequest {
                            output: Some(output.clone()),
                            include_sensitive,
                            include_superseded,
                        },
                    )?;
                    self.status = format!(
                        "exported {} memories to {}",
                        report.report.memory_count,
                        output.display()
                    );
                }
            }
            ActionKind::SyncDox { preview, .. } => {
                apply_dox_preview(&mut self.store, &preview).map_err(|error| {
                    if error.contains("coordinator capability required") {
                        format!("{error}. Relaunch the TUI with TREE_RING_COORDINATOR_TOKEN supplied by your existing secure environment.")
                    } else {
                        error
                    }
                })?;
                self.status = format!(
                    "DOX sync: {} summaries from {} files saved",
                    preview.memory_count, preview.source_count
                );
                self.search_query.clear();
                self.results.clear();
                self.selected_result = 0;
                self.mode = AppMode::Default;
            }
            ActionKind::RefreshCertification { command } => {
                self.status = format!("run externally: {command}");
            }
        }
        self.refresh_store()
    }

    fn pending_export(&mut self, target: String) {
        if target.trim().is_empty() {
            self.status = "export requires an output file".to_string();
            return;
        }
        match resolve_export_path(&self.root, target.trim()) {
            Ok(output) => {
                if output.exists() {
                    self.status = format!("export refused existing file {}", output.display());
                    return;
                }
                self.pending_action = Some(PendingAction::export(
                    output,
                    self.include_sensitive,
                    self.include_superseded,
                ));
            }
            Err(error) => self.status = error,
        }
    }

    fn show_integrations(&mut self) {
        let root = project_root_for_memory_root(&self.root, &self.launch_root);
        let scan = scan_integrations_action(IntegrationScanRequest {
            source_root: root.clone(),
        })
        .report;
        let request = IntegrationStatusRequest {
            source_root: root,
            memory_root: self.root.clone(),
            verbose: true,
        };
        self.project_health = crate::actions::integrations::project_health(&self.root, &self.store);
        self.integration_status = match status_for_scan(request, &scan) {
            Ok(status) => {
                self.status = format!("integration scan: {} detected", scan.detected_count);
                Some(status)
            }
            Err(err) => {
                self.status = format!("integration scan: activation unavailable ({err})");
                None
            }
        };
        self.selected_integration = self
            .selected_integration
            .min(scan.integrations.len().saturating_sub(1));
        self.detail_offset.set(0);
        self.integration_report = Some(scan);
        self.mode = AppMode::Integrations;
    }

    fn preview_dox_sync(&mut self) -> Result<(), String> {
        self.pending_action = None;
        let source_root =
            std::path::absolute(project_root_for_memory_root(&self.root, &self.launch_root))
                .map_err(|error| error.to_string())?;
        let identity_root =
            std::fs::canonicalize(&source_root).map_err(|error| error.to_string())?;
        let project = identity_root
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .ok_or_else(|| "DOX sync project identity is unavailable".to_string())?
            .to_string();
        let preview = sync_dox(
            None,
            DoxSyncActionRequest {
                source_root,
                project: Some(project.clone()),
                dry_run: true,
            },
        )?
        .report;
        if preview.memory_count == 0 {
            self.status = format!(
                "DOX sync: no eligible summaries in {} ({} files, {} secret-containing files skipped, {} warnings)",
                preview.root.display(),
                preview.source_count,
                preview.skipped_secret_count,
                preview.warnings.len(),
            );
        } else {
            self.status = format!(
                "DOX preview: {} summaries; nothing saved yet",
                preview.memory_count
            );
            self.pending_action = Some(PendingAction::sync_dox(
                preview,
                &project,
                &self.store_path(),
            ));
        }
        Ok(())
    }

    pub fn store_path(&self) -> PathBuf {
        let path = self.root.join("memory.sqlite");
        std::path::absolute(&path).unwrap_or(path)
    }

    fn show_evidence(&mut self) {
        let project_root = project_root_for_memory_root(&self.root, &self.launch_root);
        let evidence_dir = certification_dir_for_project(&project_root);
        let snapshot = load_snapshot(&evidence_dir);
        self.status = format!("evidence: {}", snapshot.message);
        self.evidence_snapshot = Some(snapshot);
        self.mode = AppMode::Evidence;
    }

    pub fn run_search(&mut self) -> Result<(), String> {
        if self.search_query.trim().is_empty() {
            self.results.clear();
            self.selected_result = 0;
            return Ok(());
        }
        self.results = MemoryRetriever::new(&self.store)
            .recall(
                &self.search_query,
                None,
                None,
                None,
                None,
                None,
                self.include_sensitive,
                self.include_superseded,
                100,
                true,
            )
            .map_err(|err| err.to_string())?;
        for result in &self.results {
            self.dashboard.pulse_ring(&result.memory.ring, 0.72);
        }
        self.clamp_selection();
        Ok(())
    }

    pub fn selected_memory(&self) -> Option<&MemoryEvent> {
        if self.search_query.trim().is_empty() {
            self.memories.get(self.selected_result)
        } else {
            self.results
                .get(self.selected_result)
                .map(|result| &result.memory)
        }
    }

    fn move_result(&mut self, delta: isize) {
        if self.mode == AppMode::Help || self.mode == AppMode::Evidence {
            return;
        }
        self.detail_offset.set(0);
        if self.mode == AppMode::Integrations {
            if let Some(scan) = &self.integration_report {
                if !scan.integrations.is_empty() {
                    self.selected_integration =
                        wrap_index(self.selected_integration, scan.integrations.len(), delta);
                }
            }
            return;
        }
        let len = self.visible_memory_count();
        if len == 0 {
            self.selected_result = 0;
            return;
        }
        self.selected_result = wrap_index(self.selected_result, len, delta);
    }

    fn move_ring(&mut self, delta: isize) {
        let len = self.dashboard.rings.len();
        if len > 0 {
            self.selected_ring = wrap_index(self.selected_ring, len, delta);
        }
    }

    fn clamp_selection(&mut self) {
        let result_len = self.visible_memory_count();
        if result_len == 0 {
            self.selected_result = 0;
        } else if self.selected_result >= result_len {
            self.selected_result = result_len - 1;
        }
        if !self.dashboard.rings.is_empty() && self.selected_ring >= self.dashboard.rings.len() {
            self.selected_ring = self.dashboard.rings.len() - 1;
        }
    }

    pub fn visible_memory_count(&self) -> usize {
        if self.search_query.trim().is_empty() {
            self.memories.len()
        } else {
            self.results.len()
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum PendingKind {
    Delete,
    Redact,
    Promote,
    Scar,
    Seed,
}

fn wrap_index(current: usize, len: usize, delta: isize) -> usize {
    if delta.is_negative() {
        current.checked_sub(delta.unsigned_abs()).unwrap_or(len - 1)
    } else {
        (current + delta as usize) % len
    }
}

fn resolve_export_path(root: &Path, target: &str) -> Result<PathBuf, String> {
    let path = PathBuf::from(target);
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err("export paths cannot contain '..'".to_string());
    }
    if path.is_absolute() {
        return Ok(path);
    }
    Ok(root.join("exports").join(path))
}

fn project_root_for_memory_root(root: &Path, launch_root: &Path) -> PathBuf {
    if root.file_name().and_then(|name| name.to_str()) == Some(".tree-ring") {
        let root = if root.is_absolute() {
            root.to_path_buf()
        } else {
            launch_root.join(root)
        };
        root.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(launch_root)
            .to_path_buf()
    } else {
        // A custom database location does not identify the source project.
        launch_root.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use ratatui::crossterm::event::{KeyCode, KeyEvent};
    use tempfile::{tempdir, TempDir};

    use super::*;

    fn app(dir: &TempDir) -> App {
        App::new(dir.path().join(".tree-ring"), None).unwrap()
    }

    fn confirm(app: &mut App) {
        app.handle_key(KeyEvent::new(
            KeyCode::Char('y'),
            ratatui::crossterm::event::KeyModifiers::NONE,
        ))
        .unwrap();
    }

    #[test]
    fn dox_sync_previews_without_writes_and_cancel_discards_candidates() {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("AGENTS.md"),
            "# Project rules\n\nRead source contracts before editing.\n",
        )
        .unwrap();
        let mut app = app(&dir);

        app.execute_slash_command("/sync").unwrap();

        let pending = app.pending_action.as_ref().unwrap();
        assert!(pending
            .summary
            .contains("1 DOX summaries from 1 AGENTS.md files"));
        assert!(pending.summary.contains("Project:"));
        assert!(pending
            .summary
            .contains(&app.store_path().display().to_string()));
        assert_eq!(app.dashboard.total, 0);
        assert!(app.store.list_all(true).unwrap().is_empty());
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        assert!(app.pending_action.is_none());
        assert!(app.store.list_all(true).unwrap().is_empty());
    }

    #[test]
    fn dox_sync_applies_the_reviewed_snapshot_and_repeated_sync_does_not_duplicate() {
        let dir = tempdir().unwrap();
        let source = dir.path().join("AGENTS.md");
        fs::write(
            &source,
            "# Project rules\n\nRead source contracts before editing.\n",
        )
        .unwrap();
        let mut app = app(&dir);
        app.execute_slash_command("/search nonexistent").unwrap();
        app.execute_slash_command("/sync").unwrap();
        let reviewed = match &app.pending_action.as_ref().unwrap().kind {
            ActionKind::SyncDox { preview, .. } => preview.events.clone(),
            other => panic!("unexpected action {other:?}"),
        };
        fs::write(
            &source,
            "# Project rules\n\nChanged instructions must not enter an earlier preview.\n",
        )
        .unwrap();

        confirm(&mut app);

        let memories = app.store.list_all(true).unwrap();
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].summary, reviewed[0].summary);
        assert_eq!(memories[0].project, reviewed[0].project);
        assert_eq!(app.dashboard.total, 1);
        assert_eq!(app.memories.len(), 1);
        assert!(app.search_query.is_empty());
        assert!(app.status.contains("1 summaries from 1 files saved"));

        for _ in 0..2 {
            app.execute_slash_command("/sync").unwrap();
            confirm(&mut app);
            assert_eq!(app.dashboard.total, 1);
            assert_eq!(app.store.list_all(true).unwrap()[0].id, reviewed[0].id);
        }
        assert!(app.store.list_all(true).unwrap()[0]
            .summary
            .contains("Changed instructions"));
    }

    #[test]
    fn dox_sync_with_no_sources_reports_no_candidates_without_confirmation() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);
        app.execute_slash_command("/sync").unwrap();
        assert!(app.pending_action.is_none());
        assert!(app.status.contains("no eligible summaries"));
        assert_eq!(app.dashboard.total, 0);
    }

    #[test]
    fn coordinated_dox_sync_denial_is_visible_and_atomic() {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join("AGENTS.md"),
            "# Project rules\n\nRead source contracts before editing.\n",
        )
        .unwrap();
        let root = dir.path().join(".tree-ring");
        let mut setup = SQLiteMemoryStore::open(root.join("memory.sqlite")).unwrap();
        setup
            .enable_coordinated_policy(Some("test-coordinator"))
            .unwrap();
        drop(setup);
        let context = WriteContext::new(Some("worker".to_string()), None, "tui-test").unwrap();
        let mut app =
            App::new_with_context(root, None, context, Some("worker".to_string())).unwrap();
        app.execute_slash_command("/sync").unwrap();
        assert!(app.pending_action.is_some());
        assert!(app.store.list_all(true).unwrap().is_empty());

        confirm(&mut app);

        assert!(app.status.contains("action failed: authorization denied"));
        assert!(app.status.contains("TREE_RING_COORDINATOR_TOKEN"));
        assert!(app.pending_action.is_none());
        assert!(!app.should_quit);
        assert!(app.store.list_all(true).unwrap().is_empty());
        assert_eq!(app.dashboard.total, 0);
    }

    #[test]
    fn dox_preview_failure_is_visible_without_exiting_or_writing() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);
        app.root = dir.path().join("missing-project/.tree-ring");
        app.mode = AppMode::Command;
        app.command_buffer = "/sync".to_string();
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert!(app.status.starts_with("command failed:"));
        assert!(app.pending_action.is_none());
        assert!(!app.should_quit);
        assert_eq!(app.mode, AppMode::Default);
        assert!(app.store.list_all(true).unwrap().is_empty());
    }

    #[test]
    fn custom_store_sync_reads_the_launch_project_and_writes_only_the_selected_store() {
        let dir = tempdir().unwrap();
        let project = dir.path().join("project-source");
        let memory_root = dir.path().join("shared-storage");
        fs::create_dir(&project).unwrap();
        fs::write(
            project.join("AGENTS.md"),
            "# Rules\n\nUse launch project instructions.\n",
        )
        .unwrap();
        let store = SQLiteMemoryStore::open(memory_root.join("memory.sqlite")).unwrap();
        fs::write(
            memory_root.join("AGENTS.md"),
            "# Storage notes\n\nDo not import storage directory instructions.\n",
        )
        .unwrap();
        let mut app =
            App::from_store(memory_root.clone(), None, store, None, project.clone()).unwrap();

        app.execute_slash_command("/sync").unwrap();

        let pending = app.pending_action.as_ref().unwrap();
        let ActionKind::SyncDox { preview, .. } = &pending.kind else {
            panic!("expected DOX preview")
        };
        assert_eq!(preview.root, project);
        assert_eq!(preview.source_count, 1);
        assert_eq!(preview.events[0].project.as_deref(), Some("project-source"));
        assert!(preview.events[0]
            .summary
            .contains("Use launch project instructions"));
        assert!(!preview.events[0].summary.contains("storage directory"));
        assert!(app.store.list_all(true).unwrap().is_empty());
        assert!(!project.join(".tree-ring").exists());

        confirm(&mut app);

        assert_eq!(app.dashboard.total, 1);
        assert_eq!(app.store_path(), memory_root.join("memory.sqlite"));
        assert!(app.store.list_all(true).unwrap()[0]
            .summary
            .contains("Use launch project instructions"));
        assert!(!project.join(".tree-ring").exists());
    }

    #[test]
    fn relative_memory_root_resolves_to_current_project_for_source_sync() {
        assert_eq!(
            project_root_for_memory_root(Path::new(".tree-ring"), Path::new("/launch")),
            Path::new("/launch")
        );
        assert_eq!(
            project_root_for_memory_root(Path::new("./.tree-ring"), Path::new("/launch")),
            Path::new("/launch")
        );
        assert_eq!(
            project_root_for_memory_root(Path::new("/project/.tree-ring"), Path::new("/launch")),
            Path::new("/project")
        );
        for custom_root in ["memory-cache", "/shared/memory-cache"] {
            assert_eq!(
                project_root_for_memory_root(Path::new(custom_root), Path::new("/launch")),
                Path::new("/launch")
            );
        }
    }

    #[test]
    fn slash_remember_stores_and_pulses_cambium() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);

        app.execute_slash_command("/remember User likes durable summaries")
            .unwrap();

        assert_eq!(app.dashboard.total, 1);
        assert_eq!(app.dashboard.ring("cambium").unwrap().total, 1);
    }

    #[test]
    fn slash_remember_uses_shared_action_and_keeps_status_shape() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);

        app.execute_slash_command("/remember Use shared TUI remember action")
            .unwrap();

        assert!(app.status.starts_with("remembered mem_"));
        let memories = app.store.list_all(false).unwrap();
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].summary, "Use shared TUI remember action");
        assert_eq!(memories[0].ring, "cambium");
        assert_eq!(memories[0].scope, "global");
    }

    #[test]
    fn agent_context_makes_tui_remember_worker_private() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        let context = WriteContext::new(Some("reviewer".to_string()), None, "tui-test").unwrap();
        let mut app =
            App::new_with_context(root, None, context, Some("reviewer".to_string())).unwrap();

        app.execute_slash_command("/remember Keep this worker-local")
            .unwrap();

        let memories = app.store.list_all(false).unwrap();
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].scope, "agent");
        assert_eq!(memories[0].agent_profile.as_deref(), Some("reviewer"));
    }

    #[test]
    fn secret_like_remember_is_blocked() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);

        let err = app
            .execute_slash_command("/remember token sk-proj-abcdefghijklmnopqrstuvwxyz1234567890")
            .unwrap_err();

        assert!(err.contains("blocked"));
        assert_eq!(app.dashboard.total, 0);
    }

    #[test]
    fn dangerous_command_creates_pending_confirmation() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);
        app.execute_slash_command("/remember Avoid stale UI state")
            .unwrap();

        app.execute_slash_command("/forget").unwrap();

        assert!(app.pending_action.is_some());
        assert_eq!(app.dashboard.total, 1);
    }

    #[test]
    fn confirmation_executes_delete() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);
        app.execute_slash_command("/remember Avoid stale UI state")
            .unwrap();
        app.execute_slash_command("/forget").unwrap();

        confirm(&mut app);

        assert_eq!(app.dashboard.total, 0);
    }

    #[test]
    fn confirmation_reports_when_change_ring_target_is_missing() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);
        app.status = "marked stale memory as heartwood".to_string();
        app.pending_action = Some(PendingAction::change_ring(
            "mem_missing".to_string(),
            "Missing".to_string(),
            "heartwood",
            "lesson",
        ));

        confirm(&mut app);

        assert_eq!(app.status, "memory not found: mem_missing");
    }

    #[test]
    fn coordinated_worker_denial_is_visible_without_exiting_the_tui() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        let db_path = root.join("memory.sqlite");
        let mut setup = SQLiteMemoryStore::open(&db_path).unwrap();
        setup
            .enable_coordinated_policy(Some("test-coordinator"))
            .unwrap();
        drop(setup);

        let context = WriteContext::new(Some("worker-a".to_string()), None, "tui-test").unwrap();
        let mut app =
            App::new_with_context(root, None, context, Some("worker-a".to_string())).unwrap();
        app.execute_slash_command("/remember Keep this worker-local")
            .unwrap();
        app.execute_slash_command("/promote").unwrap();

        app.handle_key(KeyEvent::new(
            KeyCode::Char('y'),
            ratatui::crossterm::event::KeyModifiers::NONE,
        ))
        .unwrap();

        assert!(app.status.contains("action failed: authorization denied"));
        assert!(app.pending_action.is_none());
        assert_eq!(app.store.list_all(false).unwrap()[0].ring, "cambium");
    }

    #[test]
    fn coordinated_unprofiled_remember_failure_is_visible_without_exiting_the_tui() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        let db_path = root.join("memory.sqlite");
        let mut setup = SQLiteMemoryStore::open(&db_path).unwrap();
        setup
            .enable_coordinated_policy(Some("test-coordinator"))
            .unwrap();
        drop(setup);

        let context = WriteContext::new(None, None, "tui-test").unwrap();
        let mut app = App::new_with_context(root, None, context, None).unwrap();
        app.mode = AppMode::Command;
        app.command_buffer = "/remember Attempt a shared default".to_string();

        app.handle_key(KeyEvent::new(
            KeyCode::Enter,
            ratatui::crossterm::event::KeyModifiers::NONE,
        ))
        .unwrap();

        assert!(app.status.contains("command failed: authorization denied"));
        assert_eq!(app.mode, AppMode::Default);
        assert_eq!(app.dashboard.total, 0);
    }

    #[test]
    fn slash_rings_switches_exploded_mode() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);

        app.execute_slash_command("/rings").unwrap();

        assert_eq!(app.mode, AppMode::Exploded);
    }

    #[test]
    fn active_search_without_hits_does_not_fall_back_to_browse_selection() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);
        app.execute_slash_command("/remember Stored memory")
            .unwrap();

        app.execute_slash_command("/search absent needle").unwrap();

        assert!(app.results.is_empty());
        assert!(app.selected_memory().is_none());
    }

    #[test]
    fn slash_export_requires_target() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);

        app.execute_slash_command("/export").unwrap();

        assert!(app.pending_action.is_none());
        assert_eq!(app.status, "export requires an output file");
    }

    #[test]
    fn slash_export_can_be_cancelled_without_writing() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);
        app.execute_slash_command("/remember Exportable lesson")
            .unwrap();

        app.execute_slash_command("/export backup.jsonl").unwrap();
        app.handle_key(KeyEvent::new(
            KeyCode::Char('n'),
            ratatui::crossterm::event::KeyModifiers::NONE,
        ))
        .unwrap();

        assert!(!dir
            .path()
            .join(".tree-ring")
            .join("exports")
            .join("backup.jsonl")
            .exists());
        assert_eq!(app.status, "action cancelled");
    }

    #[test]
    fn confirmed_export_uses_shared_action_and_keeps_default_filters() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);
        app.execute_slash_command("/remember Export through shared TUI action")
            .unwrap();
        app.execute_slash_command("/export shared.jsonl").unwrap();
        confirm(&mut app);

        let output = dir.path().join(".tree-ring/exports/shared.jsonl");
        let jsonl = fs::read_to_string(output).unwrap();
        assert!(jsonl.contains("tree_ring_memory_export"));
        assert!(jsonl.contains("Export through shared TUI action"));
    }

    #[test]
    fn export_path_rejects_parent_dir_in_relative_and_absolute_targets() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");

        let relative_error = resolve_export_path(&root, "../outside.jsonl").unwrap_err();
        assert!(relative_error.contains(".."));

        let absolute_with_parent = std::env::current_dir()
            .unwrap()
            .join("exports")
            .join("..")
            .join("outside.jsonl");
        assert!(absolute_with_parent.is_absolute());
        let absolute_error =
            resolve_export_path(&root, &absolute_with_parent.to_string_lossy()).unwrap_err();
        assert!(absolute_error.contains(".."));
    }

    #[test]
    fn export_path_allows_absolute_target_without_parent_dir() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        let absolute = std::env::current_dir()
            .unwrap()
            .join("tree-ring-export.jsonl");

        let resolved = resolve_export_path(&root, &absolute.to_string_lossy()).unwrap();

        assert_eq!(resolved, absolute);
    }

    #[test]
    fn confirmed_export_writes_jsonl_with_default_privacy_filters() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);
        app.execute_slash_command("/remember Public lesson")
            .unwrap();
        let mut sensitive = MemoryEvent::new("Private detail", "lesson").unwrap();
        sensitive.sensitivity = "private".to_string();
        app.store.put(&sensitive).unwrap();

        app.execute_slash_command("/export backup.jsonl").unwrap();
        confirm(&mut app);

        let output = dir
            .path()
            .join(".tree-ring")
            .join("exports")
            .join("backup.jsonl");
        let jsonl = fs::read_to_string(output).unwrap();
        assert!(jsonl.contains("Public lesson"));
        assert!(!jsonl.contains("Private detail"));
        assert!(app.status.contains("exported 1 memories"));
    }

    #[test]
    fn confirmed_consolidation_creates_summary_then_idempotent_status() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);
        app.execute_slash_command("/remember First durable lesson")
            .unwrap();
        app.execute_slash_command("/remember Second durable lesson")
            .unwrap();

        app.execute_slash_command("/consolidate").unwrap();
        confirm(&mut app);
        let first_status = app.status.clone();
        assert!(first_status.contains("consolidation created"));
        assert!(app.dashboard.total > 2);

        app.execute_slash_command("/consolidate").unwrap();
        confirm(&mut app);

        assert!(app.status.contains("consolidation unchanged"));
    }

    #[test]
    fn slash_integrations_scans_project_root_markers() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("AGENTS.md"), "# Rules").unwrap();
        fs::create_dir_all(dir.path().join("revolve")).unwrap();
        fs::create_dir_all(dir.path().join(".codex")).unwrap();
        let mut app = app(&dir);

        app.execute_slash_command("/integrations").unwrap();

        assert_eq!(app.mode, AppMode::Integrations);
        let report = app.integration_report.as_ref().unwrap();
        assert!(report.detected_count >= 1);
        assert!(report.by_id("codex").unwrap().markers.iter().any(|marker| {
            marker.origin == crate::activation::adapters::MarkerOrigin::Project
                && marker.path == ".codex"
        }));
        assert!(app.status.contains("integration scan"));
    }

    #[test]
    fn slash_evidence_opens_missing_evidence_state() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);

        app.execute_slash_command("/evidence").unwrap();

        assert_eq!(app.mode, AppMode::Evidence);
        let snapshot = app.evidence_snapshot.as_ref().unwrap();
        assert_eq!(snapshot.status, crate::evidence::EvidenceStatus::Missing);
        assert!(app.status.contains("evidence"));
    }

    #[test]
    fn slash_evidence_refresh_requires_confirmation_without_running() {
        let dir = tempdir().unwrap();
        let mut app = app(&dir);

        app.execute_slash_command("/evidence refresh").unwrap();

        assert!(app.pending_action.is_some());
        assert!(app
            .pending_action
            .as_ref()
            .unwrap()
            .summary
            .contains("Refresh certification"));
        confirm(&mut app);
        assert!(app
            .status
            .contains("run externally: sh scripts/certify-tree-ring.sh"));
    }
}
