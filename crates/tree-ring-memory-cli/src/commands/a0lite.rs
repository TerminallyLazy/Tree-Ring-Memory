//! A0 Lite owns the chat and checkpoint; only typed, bounded tool inputs cross stdin.
use crate::actions::{
    recall::task_recall,
    remember::{capture, CaptureRequest},
};
use serde::Deserialize;
use serde_json::json;
use tree_ring_memory_cli::activation::{
    self, adapters::ActivationProject, preflight, PreflightRequest,
};
use tree_ring_memory_core::SensitivityGuard;
use tree_ring_memory_sqlite::{SQLiteMemoryStore, WriteContext};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    chat: String,
    event: Event,
}

#[derive(Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
enum Event {
    SessionStart {},
    Lifecycle {},
    Recall {
        query: String,
    },
    Capture {
        checkpoint: String,
        slot: u8,
        summary: String,
        event_type: String,
    },
}

pub(crate) fn run(project: &ActivationProject, input: &str) -> Result<(), String> {
    let request: Request = serde_json::from_str(input).map_err(|_| "invalid A0 Lite hook input")?;
    let start = PreflightRequest::a0lite(&request.chat)?;
    let root = &project.memory_root;
    if activation::bridge::lifecycle_memory_root_absent(project)? {
        if matches!(request.event, Event::SessionStart {}) {
            return Ok(());
        }
        return Err("missing project store".into());
    }
    let manifest = activation::manifest::runtime_manifest(root)?;
    if manifest.project_root_fingerprint != preflight::project_fingerprint(&project.project_root) {
        return Err("store belongs to a different checkout".into());
    }
    crate::ensure_manifest_preflight_ready(&manifest, "a0lite", false)?;
    let db = root.join("memory.sqlite");
    if db.is_symlink() || !db.is_file() {
        return Err("invalid project database".into());
    }
    let name = preflight::project_scope_name(project).map_err(|e| e.to_string())?;
    let identity = &start.identity;
    match request.event {
        Event::SessionStart {} => {
            let store = SQLiteMemoryStore::open_read_only(db).map_err(|e| e.to_string())?;
            let response = activation::run_preflight(&store, project, &manifest, start)
                .map_err(|e| e.to_string())?;
            println!(
                "{}",
                preflight::render_json_context(&response).map_err(|e| e.to_string())?
            );
        }
        Event::Lifecycle {} => {
            let report = SQLiteMemoryStore::daily_lifecycle(
                &db,
                Some(&activation::project_alias(&name)),
                Some(&identity.agent_profile),
            )
            .map_err(|e| e.to_string())?;
            println!("{}", json!(report));
        }
        Event::Recall { query } => {
            if query.len() > 256
                || query.chars().any(char::is_control)
                || SensitivityGuard::default().inspect(&query).sensitivity != "normal"
            {
                return Err("use a short, safe search phrase".into());
            }
            let store = SQLiteMemoryStore::open_read_only(db).map_err(|e| e.to_string())?;
            let result = task_recall(
                &store,
                &query,
                &name,
                &identity.agent_profile,
                &identity.workflow_id,
                &identity.session_id,
                8,
            )?;
            println!(
                "{}",
                json!({"context":preflight::task_context(result.results)})
            );
        }
        Event::Capture {
            checkpoint,
            slot,
            summary,
            event_type,
        } => {
            let checkpoint = Uuid::parse_str(&checkpoint).map_err(|_| "invalid checkpoint")?;
            if !(1..=3).contains(&slot)
                || summary.len() > 512
                || summary.trim().is_empty()
                || summary.chars().any(char::is_control)
            {
                return Err("invalid A0 Lite capture candidate".into());
            }
            let ring = match event_type.as_str() {
                "warning" => "scar",
                "seed" => "seed",
                _ => "cambium",
            };
            let context =
                WriteContext::new(Some(identity.agent_profile.clone()), None, "a0lite:capture")
                    .map_err(|e| e.to_string())?;
            let mut store =
                SQLiteMemoryStore::open_with_context(db, context).map_err(|e| e.to_string())?;
            let report = capture(
                &mut store,
                CaptureRequest {
                    summary,
                    event_type,
                    ring: ring.into(),
                    project: activation::project_alias(&name),
                    agent_profile: identity.agent_profile.clone(),
                    workflow_id: identity.workflow_id.clone(),
                    session_id: identity.session_id.clone(),
                    operation_id: format!("auto-{checkpoint}-{slot}"),
                    source_ref: format!("agent-checkpoint:{checkpoint}"),
                    tags: vec![],
                },
            )?;
            println!(
                "{}",
                json!({"id":report.memory.id, "created":report.created})
            );
        }
    }
    Ok(())
}
