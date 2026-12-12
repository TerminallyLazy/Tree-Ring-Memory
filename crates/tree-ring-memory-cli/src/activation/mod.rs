use serde::{Deserialize, Serialize};

pub const ACTIVATION_SCHEMA_VERSION: u16 = 1;
pub const ACTIVATION_PROTOCOL_VERSION: u16 = 1;
pub const RECEIPT_RETENTION_PER_WORKER: usize = 100;
pub const RECEIPT_RETENTION_DAYS: i64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ActivationState {
    Active,
    ConfiguredAwaitingProof,
    ActiveIsolated,
    NeedsTrust,
    NeedsProjectMount,
    NeedsPlugin,
    NeedsUserReview,
    Unsupported,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AdapterCapability {
    NativePreflight,
    WrapperPreflight,
    GuidanceOnly,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionIdentity {
    pub agent_profile: String,
    pub workflow_id: String,
    pub session_id: String,
}

/// Infer a label only for a canonical, initialized project. Never adopt an
/// unrelated database, a copied activation manifest, or the caller's cwd.
pub fn local_project_label(root: &std::path::Path) -> Result<Option<String>, String> {
    if root.file_name() != Some(std::ffi::OsStr::new(".tree-ring"))
        || !root
            .join("activation.json")
            .try_exists()
            .map_err(|e| e.to_string())?
    {
        return Ok(None);
    }
    let project = adapters::ActivationProject::from_memory_root(root.to_owned())?;
    let manifest = bridge::load_init_manifest_no_follow(&project)?
        .ok_or("project activation is unavailable")?;
    if manifest.project_root_fingerprint != preflight::project_fingerprint(&project.project_root) {
        return Err(
            "activation belongs to a different checkout; review the store before writing".into(),
        );
    }
    let name = preflight::project_scope_name(&project).map_err(|e| e.to_string())?;
    Ok(Some(lifecycle::normalized("project", &name)))
}

pub fn project_alias(label: &str) -> String {
    lifecycle::normalized("project", label)
}

pub mod adapters;
pub mod bridge;
pub mod launcher;
pub mod lifecycle;
pub mod manifest;
pub mod preflight;

pub use lifecycle::{
    parse_lifecycle_hook, render_capture_checkpoint, render_lifecycle_hook, CaptureCheckpoint,
    LifecycleHookEvent, LifecycleHookRequest,
};
#[allow(unused_imports)]
pub use manifest::{
    load_manifest, load_or_create_manifest, prune_receipts, write_receipt, ActivationManifest,
    ActivationReceipt, HarnessActivation, OwnedBridgeFile, OwnedManagedBlock,
};
#[allow(unused_imports)]
pub use preflight::{
    parse_adapter_stdin, render_claude_session_start, render_json_context, render_pi_context,
    run_preflight, ActivationError, ActivationReceiptSummary, PreflightContextFormat,
    PreflightRequest, PreflightResponse,
};
