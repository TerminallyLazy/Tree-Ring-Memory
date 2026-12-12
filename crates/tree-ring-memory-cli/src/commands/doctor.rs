use std::path::Path;

use serde_json::json;
use tree_ring_memory_cli::activation;
use tree_ring_memory_sqlite::SQLiteMemoryStore;

use crate::actions::integrations::{status as integration_status_action, IntegrationStatusRequest};
use crate::print_integration_status_report;

pub(crate) fn run(root: &Path, as_json: bool) -> Result<(), String> {
    let project = activation::adapters::ActivationProject::from_memory_root(root.to_owned())?;
    let checkout = std::fs::canonicalize(&project.project_root).map_err(|e| e.to_string())?;
    let database = root.join("memory.sqlite");
    let state = if activation::bridge::lifecycle_memory_root_absent(&project)? {
        "uninitialized"
    } else if activation::bridge::load_init_manifest_no_follow(&project)?.is_none() {
        "missing-manifest"
    } else if !database.is_file() || database.is_symlink() {
        "invalid-database"
    } else {
        "initialized"
    };
    if state != "initialized" {
        let step = if state == "uninitialized" {
            "Run tree-ring init in the intended checkout to opt in."
        } else {
            "Review the existing store and activation files before repair."
        };
        if as_json {
            println!("{}", json!({"state":state,"next_step":step}));
        } else {
            println!("Checkout {}\nStore {state}\n{step}", checkout.display());
        }
        return Ok(());
    }
    let alias = activation::local_project_label(root)?.ok_or("missing checkout identity")?;
    let name = checkout
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or("missing checkout name")?;
    let report = integration_status_action(IntegrationStatusRequest {
        source_root: project.project_root,
        memory_root: root.to_owned(),
        verbose: true,
    })?;
    let store = SQLiteMemoryStore::open_read_only(database).map_err(|e| e.to_string())?;
    let info = store.health(name, &alias).map_err(|e| e.to_string())?;
    let other = info.live - info.matched_project - info.missing_project - info.placeholder_project;
    if as_json {
        println!(
            "{}",
            json!({"state":state,"store_id":report.store_id,"integrations":report.integrations,
            "live_normal":info.live,"matched_project":info.matched_project,"missing_project":info.missing_project,
            "placeholder_project":info.placeholder_project,"other_project":other,
            "live_captures":info.captures,"last_live_capture_unix":info.latest_capture_unix,
            "model_use":"unverified"})
        );
    } else {
        println!(
            "Checkout {}\nStore {state} · {} live normal records · {} match this project",
            checkout.display(),
            info.live,
            info.matched_project
        );
        println!(
            "Unassigned {} · placeholder {} · other project {}",
            info.missing_project, info.placeholder_project, other
        );
        println!(
            "Current project captures {} · last capture (Unix) {}",
            info.captures,
            info.latest_capture_unix
                .map(|v| v.to_string())
                .unwrap_or_else(|| "none".into())
        );
        println!("A receipt proves recall ran. Whether the agent used it is unverified.");
        print_integration_status_report(&report, false)?;
    }
    Ok(())
}
