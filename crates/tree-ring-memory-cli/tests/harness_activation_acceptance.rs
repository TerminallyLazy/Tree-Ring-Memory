#![cfg(unix)]

use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    io::{Seek, Write},
    os::unix::fs::{symlink, MetadataExt},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::tempdir;

const FIXTURE_TEXTS: [&str; 4] = [
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/harness-activation/codex.json"
    )),
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/harness-activation/claude-code.json"
    )),
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/harness-activation/pi.json"
    )),
    include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/harness-activation/agent-zero.json"
    )),
];
const PROJECT_NAME: &str = "fixture-project";
const WORKFLOW_ID: &str = "fixture-flow";
const SEEDED_MEMORY: &str =
    "fixture project startup constraints require deterministic source safe evidence";
const RAW_TASK_HINT: &str = "fixture project startup constraints";
const CAPABILITY_SENTINEL: &str = "fixture-coordinator-capability-must-not-persist";

const HOOK_EVENTS: [&str; 4] = ["SessionStart", "SubagentStart", "Stop", "SubagentStop"];

fn lifecycle_input(event: &str, cwd: &Path) -> Value {
    json!({
        "hook_event_name": event, "cwd": cwd, "session_id": "worktree-session",
        "agent_id": "worktree-worker", "agent_type": "reviewer", "stop_hook_active": false
    })
}

fn hook_output(mut command: Command, input: &Value) -> Output {
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("TREE_RING_") {
            command.env_remove(key);
        }
    }
    // An inherited hook can correctly exit before reading stdin. Prepare
    // the complete event first so an early exit cannot race the test writer.
    let mut event = tempfile::tempfile().unwrap();
    serde_json::to_writer(&mut event, input).unwrap();
    event.rewind().unwrap();
    command.stdin(event).output().unwrap()
}

#[test]
fn inherited_old_and_new_hooks_skip_uninitialized_linked_worktrees_without_touching_main_store() {
    let temp = tempdir().unwrap();
    let project = temp.path().join("Main Project With Spaces");
    let worktree = temp.path().join("Linked Worktree With Spaces");
    for directory in [".codex", ".claude"] {
        fs::create_dir_all(project.join(directory)).unwrap();
    }
    let git = |args: &[&OsStr]| {
        let output = Command::new("git")
            .current_dir(&project)
            .args(args)
            .output()
            .unwrap();
        assert_success("git fixture", &output);
    };
    git(&[OsStr::new("init"), OsStr::new("--quiet")]);
    git(&[
        OsStr::new("-c"),
        OsStr::new("user.name=Fixture"),
        OsStr::new("-c"),
        OsStr::new("user.email=fixture@example.invalid"),
        OsStr::new("-c"),
        OsStr::new("commit.gpgsign=false"),
        OsStr::new("commit"),
        OsStr::new("--allow-empty"),
        OsStr::new("-m"),
        OsStr::new("fixture"),
    ]);
    git(&[
        OsStr::new("worktree"),
        OsStr::new("add"),
        OsStr::new("--detach"),
        worktree.as_os_str(),
    ]);
    fs::create_dir_all(worktree.join("src/Nested Folder")).unwrap();
    let initialized = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
        .current_dir(&project)
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", temp.path().join("fixture-home"))
        .args(["--json", "welcome", "--init", "--no-animation"])
        .output()
        .unwrap();
    assert_success("main fixture init", &initialized);
    let main_snapshot = ["memory.sqlite", "activation.json"].map(|name| {
        (
            name,
            fs::read(project.join(".tree-ring").join(name)).unwrap(),
        )
    });
    let runtime_path = format!(
        "{}:/usr/bin:/bin",
        Path::new(env!("CARGO_BIN_EXE_tree-ring"))
            .parent()
            .unwrap()
            .display()
    );
    for (harness, file) in [
        ("codex", ".codex/hooks.json"),
        ("claude-code", ".claude/settings.json"),
    ] {
        let hooks: Value = serde_json::from_slice(&fs::read(project.join(file)).unwrap()).unwrap();
        // Frozen released v4 command: the upgraded binary must handle inherited old hooks too.
        let old = format!(
            r#"project_root="$(git rev-parse --show-toplevel 2>/dev/null || pwd)"; tree_ring="$project_root/.tree-ring/bin/tree-ring"; if [ ! -x "$tree_ring" ]; then tree_ring=tree-ring; fi; exec "$tree_ring" --root "$project_root/.tree-ring" integrations hook --harness {harness} --input-json-stdin"#
        );
        for event in HOOK_EVENTS {
            let new = hooks["hooks"][event][0]["hooks"][0]["command"]
                .as_str()
                .unwrap();
            for cwd in [&worktree, &worktree.join("src/Nested Folder")] {
                // New commands need no installed CLI. Old commands use only the upgraded PATH CLI.
                for (command, path) in [
                    (new, "/usr/bin:/bin"),
                    (old.as_str(), runtime_path.as_str()),
                ] {
                    let mut shell = Command::new("/bin/sh");
                    shell
                        .current_dir(cwd)
                        .env("PATH", path)
                        .args(["-c", command]);
                    let output = hook_output(shell, &lifecycle_input(event, cwd));
                    assert_success("inherited worktree hook", &output);
                    assert!(output.stdout.is_empty());
                    assert!(output.stderr.is_empty());
                }
            }
        }
    }
    assert!(!worktree.join(".tree-ring").exists());
    assert!(!worktree.join("src/Nested Folder/.tree-ring").exists());
    for (name, bytes) in main_snapshot {
        assert_eq!(
            fs::read(project.join(".tree-ring").join(name)).unwrap(),
            bytes
        );
    }
    assert!(!project.join(".tree-ring/activation/receipts").exists());
}

#[test]
fn lifecycle_skip_keeps_invalid_existing_roots_and_activation_visible() {
    let temp = tempdir().unwrap();
    for shape in [
        "directory",
        "file",
        "dangling-symlink",
        "directory-symlink",
        "malformed-manifest",
    ] {
        let project = temp.path().join(shape);
        fs::create_dir(&project).unwrap();
        let root = project.join(".tree-ring");
        match shape {
            "directory" => fs::create_dir(&root).unwrap(),
            "file" => fs::write(&root, "not a directory").unwrap(),
            "dangling-symlink" => symlink(project.join("absent"), &root).unwrap(),
            "directory-symlink" => {
                let external = temp.path().join("external-store");
                fs::create_dir(&external).unwrap();
                symlink(&external, &root).unwrap();
            }
            "malformed-manifest" => {
                fs::create_dir(&root).unwrap();
                fs::write(root.join("activation.json"), "broken-json").unwrap();
            }
            _ => unreachable!(),
        }
        for harness in ["codex", "claude-code"] {
            for event in HOOK_EVENTS {
                let mut cli = Command::new(env!("CARGO_BIN_EXE_tree-ring"));
                cli.current_dir(&project).arg("--root").arg(&root).args([
                    "integrations",
                    "hook",
                    "--harness",
                    harness,
                    "--input-json-stdin",
                ]);
                let output = hook_output(cli, &lifecycle_input(event, &project));
                assert!(!output.status.success(), "{shape}/{harness}/{event}");
                assert!(output.stdout.is_empty());
                assert!(!output.stderr.is_empty());
            }
        }
        assert!(!root.join("memory.sqlite").exists());
    }
}

#[test]
fn absent_root_skip_still_validates_harness_input_and_project_paths() {
    let temp = tempdir().unwrap();
    let project = temp.path().join("project");
    fs::create_dir(&project).unwrap();
    let link = temp.path().join("linked-project");
    symlink(&project, &link).unwrap();
    let valid = lifecycle_input("SessionStart", &project);
    let mut forbidden = valid.clone();
    forbidden["memory_root"] = json!("elsewhere");
    let cases = [
        (project.join(".tree-ring"), "unknown", valid.clone()),
        (project.join(".tree-ring"), "codex", json!({})),
        (project.join(".tree-ring"), "codex", forbidden),
        (project.join("custom-store"), "codex", valid.clone()),
        (link.join(".tree-ring"), "codex", valid.clone()),
        (
            project.join(".tree-ring"),
            "codex",
            lifecycle_input("SessionStart", temp.path()),
        ),
    ];
    for (root, harness, input) in cases {
        let mut cli = Command::new(env!("CARGO_BIN_EXE_tree-ring"));
        cli.current_dir(&project).arg("--root").arg(root).args([
            "integrations",
            "hook",
            "--harness",
            harness,
            "--input-json-stdin",
        ]);
        let output = hook_output(cli, &input);
        assert!(!output.status.success());
        assert!(!output.stderr.is_empty());
    }
    // Explicit preflight remains strict; the no-op is limited to lifecycle hooks.
    let output = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
        .current_dir(&project)
        .args([
            "integrations",
            "preflight",
            "--harness",
            "codex",
            "--agent-profile",
            "codex",
            "--workflow-id",
            "fixture",
            "--session-id",
            "fixture",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!project.join(".tree-ring").exists());
}

#[test]
fn generated_hooks_capture_and_recall_across_sessions_with_only_a_local_runtime() {
    let temp = tempdir().unwrap();
    let project = temp.path().join("Project With Spaces");
    fs::create_dir_all(project.join(".codex")).unwrap();
    fs::create_dir_all(project.join(".claude")).unwrap();
    fs::create_dir_all(project.join("src/nested")).unwrap();
    fs::create_dir_all(project.join(".tree-ring/bin")).unwrap();
    symlink(
        env!("CARGO_BIN_EXE_tree-ring"),
        project.join(".tree-ring/bin/tree-ring"),
    )
    .unwrap();
    assert_success(
        "git init",
        &Command::new("git")
            .args(["init", "--quiet"])
            .arg(&project)
            .output()
            .unwrap(),
    );
    let init = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
        .current_dir(&project)
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", temp.path().join("fixture-home"))
        .args(["--json", "welcome", "--init", "--no-animation"])
        .output()
        .unwrap();
    assert_success("local init", &init);
    let onboarding: Value = serde_json::from_slice(&init.stdout).unwrap();
    assert_eq!(onboarding["initialized"], true);
    assert!(onboarding["activation"]["store_id"].is_string());
    assert!(onboarding["activation"]["integrations"]
        .as_array()
        .unwrap()
        .iter()
        .all(|entry| entry["state"] != "active"));
    let run = |command: &str, input: Value| {
        let mut child = Command::new("/bin/sh")
            .args(["-c", command])
            .current_dir(project.join("src/nested"))
            .env("PATH", "/usr/bin:/bin")
            .env_remove("TREE_RING_AGENT_PROFILE")
            .env_remove("TREE_RING_WORKFLOW_ID")
            .env_remove("TREE_RING_SESSION_ID")
            .env_remove("TREE_RING_COORDINATOR_TOKEN")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        serde_json::to_writer(child.stdin.take().unwrap(), &input).unwrap();
        let output = child.wait_with_output().unwrap();
        assert_success("generated lifecycle command", &output);
        output
    };
    for (harness, file) in [
        ("codex", ".codex/hooks.json"),
        ("claude-code", ".claude/settings.json"),
    ] {
        let hooks: Value = serde_json::from_slice(&fs::read(project.join(file)).unwrap()).unwrap();
        let command = |event: &str| {
            hooks["hooks"][event][0]["hooks"][0]["command"]
                .as_str()
                .unwrap()
        };
        let stop = run(
            command("Stop"),
            json!({
                "hook_event_name": "Stop", "session_id": "old-session",
                "cwd": project.join("src/nested"), "stop_hook_active": false,
                "last_assistant_message": "private-output-must-not-enter-memory",
                "transcript_path": "/missing/private-transcript.jsonl"
            }),
        );
        let checkpoint = output_json("checkpoint", &stop);
        let reason = checkpoint["reason"].as_str().unwrap();
        let summary = format!("{harness} requires reversible database migrations");
        let capture = reason
            .lines()
            .nth(1)
            .unwrap()
            .replace("$SUMMARY", &summary)
            .replace(
                "--event-type decision --ring cambium",
                "--event-type lesson --ring scar",
            );
        run(&capture, json!({}));
        // Retrying the supplied operation must not create a duplicate memory.
        run(&capture, json!({}));
        let second_stop = run(
            command("Stop"),
            json!({
                "hook_event_name": "Stop", "session_id": "old-session",
                "cwd": project, "stop_hook_active": true
            }),
        );
        assert_eq!(output_json("second stop", &second_stop), json!({}));
        let start = run(
            command("SessionStart"),
            json!({
                "hook_event_name": "SessionStart", "session_id": "new-session",
                "cwd": project.join("src/nested"), "source": "startup"
            }),
        );
        let response = output_json("new session", &start);
        let context = response["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(context.contains(&summary), "{context}");
        assert!(!context.contains("private-output"));
        let status = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
            .current_dir(&project)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path().join("fixture-home"))
            .args(["--json", "integrations", "status", "--verbose"])
            .output()
            .unwrap();
        assert_success("status after recall", &status);
        let status = output_json("status after recall", &status);
        let current = record_by_id(&status["integrations"], harness);
        assert_eq!(current["last_recall_result_count"], 1);
        assert_eq!(current["last_recall_query_class"], "startup_fallback");
        let other_harness = if harness == "codex" {
            "claude-code"
        } else {
            "codex"
        };
        assert!(
            !context.contains(&format!("{other_harness} requires")),
            "private agent memory leaked"
        );
        let worker = run(
            command("SubagentStart"),
            json!({
                "hook_event_name": "SubagentStart", "session_id": "new-session", "cwd": project,
                "agent_id": "worker-1", "agent_type": "reviewer"
            }),
        );
        assert!(!String::from_utf8_lossy(&worker.stdout).contains(&summary));
        fs::remove_file(project.join(file)).unwrap();
        let doctor = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
            .current_dir(&project)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path().join("fixture-home"))
            .args(["--json", "doctor"])
            .output()
            .unwrap();
        let report = output_json("doctor after missing hook", &doctor);
        let entry = record_by_id(&report["integrations"], harness);
        assert_eq!(entry["state"], "needs-user-review");
        assert!(entry["last_recall_result_count"].is_null());
    }
    let store = tree_ring_memory_sqlite::SQLiteMemoryStore::open_read_only(
        project.join(".tree-ring/memory.sqlite"),
    )
    .unwrap();
    assert_eq!(store.list_all(false).unwrap().len(), 2);
    assert!(!project.join("src/nested/.tree-ring").exists());
}

#[test]
fn shipped_fixtures_declare_only_project_local_versioned_activation_contracts() {
    let fixture_map = fixtures();
    assert_eq!(
        fixture_map.keys().map(String::as_str).collect::<Vec<_>>(),
        ["agent-zero", "claude-code", "codex", "pi"]
    );

    let expected = BTreeMap::from([
        (
            "agent-zero",
            (
                "needs-plugin",
                vec![".tree-ring/activation/agent-zero.json"],
            ),
        ),
        (
            "claude-code",
            (
                "configured-awaiting-proof",
                vec![
                    ".claude/skills/tree-ring-memory/SKILL.md",
                    ".claude/settings.json",
                ],
            ),
        ),
        (
            "codex",
            (
                "configured-awaiting-proof",
                vec![
                    ".agents/skills/tree-ring-memory/SKILL.md",
                    ".codex/hooks.json",
                    "AGENTS.md",
                ],
            ),
        ),
        (
            "pi",
            (
                "needs-trust",
                vec![
                    ".agents/skills/tree-ring-memory/SKILL.md",
                    ".pi/extensions/tree-ring-memory.ts",
                ],
            ),
        ),
    ]);

    for (id, fixture) in fixture_map {
        assert_eq!(fixture["schema_version"], 1, "{id}");
        assert_eq!(fixture["harness_id"], id, "{id}");
        let expected_adapter_version = if matches!(id.as_str(), "codex" | "claude-code") {
            "4"
        } else {
            "1"
        };
        assert_eq!(fixture["adapter_version"], expected_adapter_version, "{id}");
        assert_eq!(
            fixture["expected_activation_state_before_proof"],
            expected[id.as_str()].0,
            "{id}"
        );
        assert_eq!(
            strings(&fixture["expected_bridge_paths"]),
            expected[id.as_str()].1,
            "{id}"
        );
        assert_eq!(fixture["seeded_memory"]["summary"], SEEDED_MEMORY);

        let serialized = serde_json::to_string(&fixture).unwrap();
        for forbidden in ["/Users/", "${HOME}", "$HOME", "~/", "\\Users\\"] {
            assert!(
                !serialized.contains(forbidden),
                "{id} depends on {forbidden}"
            );
        }
        for path in strings(&fixture["marker_paths"])
            .into_iter()
            .chain(strings(&fixture["expected_bridge_paths"]))
        {
            assert!(
                !Path::new(path).is_absolute(),
                "{id} path is not local: {path}"
            );
            assert!(!path.split('/').any(|part| part == ".."), "{id}: {path}");
        }
        let live_env = fixture["live_executable_env"].as_str().unwrap();
        assert!(live_env.starts_with("TREE_RING_LIVE_"), "{id}");
        assert!(live_env.ends_with("_EXECUTABLE"), "{id}");
    }

    let isolated_fixtures = fixtures();
    let codex = &isolated_fixtures["codex"];
    assert_eq!(codex["isolated_root"]["selected_project"], "isolated-store");
    assert_eq!(codex["isolated_root"]["memory_root"], ".tree-ring");
    assert_eq!(
        codex["isolated_root"]["canonical_project_arg"],
        "--canonical-project-root"
    );
    assert_eq!(codex["isolated_root"]["expected_state"], "active-isolated");
    assert_eq!(codex["isolated_root"]["copy_sqlite"], false);
}

#[test]
fn activation_commands_accept_equivalent_project_local_paths() {
    let temp = tempdir().unwrap();
    let project = temp.path().join("Activation Project With Spaces");
    fs::create_dir_all(project.join(".codex")).unwrap();
    let project = fs::canonicalize(project).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_tree-ring"))
            .current_dir(&project)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path().join("fixture-home"))
            .args(["--json"])
            .args(args)
            .output()
            .unwrap()
    };
    assert_success("init", &run(&["init"]));
    let manifest_before = fs::read(project.join(".tree-ring/activation.json")).unwrap();
    let hooks_before = fs::read(project.join(".codex/hooks.json")).unwrap();
    let absolute_root = project.join(".tree-ring");
    for (root, source) in [
        (".tree-ring", "."),
        ("./.tree-ring", "."),
        (".tree-ring/", "./"),
        (".tree-ring", project.to_str().unwrap()),
        (absolute_root.to_str().unwrap(), "."),
        (absolute_root.to_str().unwrap(), project.to_str().unwrap()),
    ] {
        for command in ["activate", "link", "deactivate"] {
            let output = run(&[
                "--root",
                root,
                "integrations",
                command,
                "--harness",
                "codex",
                "--source-root",
                source,
            ]);
            assert_success(&format!("{command}: root={root}, source={source}"), &output);
            let report = output_json(command, &output);
            assert_eq!(report["harness_id"], "codex");
            assert_eq!(
                report["state"],
                if command == "deactivate" {
                    "needs-user-review"
                } else {
                    "configured-awaiting-proof"
                }
            );
            assert_eq!(
                fs::read(project.join(".tree-ring/activation.json")).unwrap(),
                manifest_before
            );
            assert_eq!(
                fs::read(project.join(".codex/hooks.json")).unwrap(),
                hooks_before
            );
        }
    }
}

#[test]
fn project_instructions_can_grow_around_a_newly_created_memory_reference() {
    let temp = tempdir().unwrap();
    let project = temp.path().join("Growing Project Contract");
    fs::create_dir_all(project.join(".codex")).unwrap();
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_tree-ring"))
            .current_dir(&project)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path().join("fixture-home"))
            .arg("--json")
            .args(args)
            .output()
            .unwrap()
    };
    assert_success("initial init", &run(&["init"]));
    let agents_path = project.join("AGENTS.md");
    let reference = fs::read_to_string(&agents_path).unwrap();
    let instructions = format!(
        "# Project instructions\nPreserve existing rules.\n\n{reference}\n## Child DOX Index\nRead the owning child before editing.\n"
    );
    fs::write(&agents_path, &instructions).unwrap();
    let memory_agents = fs::read(project.join(".tree-ring/AGENTS.md")).unwrap();
    let manifest_before = fs::read(project.join(".tree-ring/activation.json")).unwrap();

    for args in [
        vec!["init"],
        vec!["integrations", "activate", "--harness", "codex"],
        vec!["integrations", "link", "--harness", "codex"],
    ] {
        let output = run(&args);
        assert_success("project instructions coexist with memory", &output);
        let report = output_json("project instructions coexist with memory", &output);
        let codex = if args[0] == "init" {
            record_by_id(&report["integrations"], "codex")
        } else {
            assert_eq!(report["changed_paths"], json!([]));
            &report
        };
        assert_eq!(codex["state"], "configured-awaiting-proof");
        assert_eq!(fs::read_to_string(&agents_path).unwrap(), instructions);
        assert_eq!(
            fs::read(project.join(".tree-ring/AGENTS.md")).unwrap(),
            memory_agents
        );
        assert_eq!(
            fs::read(project.join(".tree-ring/activation.json")).unwrap(),
            manifest_before
        );
    }

    // Only the surrounding project content is outside Tree Ring's ownership.
    let changed_reference = instructions.replace("## Tree Ring Memory", "## Changed memory rules");
    fs::write(&agents_path, &changed_reference).unwrap();
    let output = run(&[
        "integrations",
        "activate",
        "--harness",
        "codex",
        "--accept-managed-block",
    ]);
    assert_success("changed memory reference", &output);
    let report = output_json("changed memory reference", &output);
    assert_eq!(report["state"], "needs-user-review");
    assert_eq!(report["changed_paths"], json!([]));
    assert_eq!(fs::read_to_string(&agents_path).unwrap(), changed_reference);
    assert_eq!(
        fs::read(project.join(".tree-ring/activation.json")).unwrap(),
        manifest_before
    );
}

#[test]
fn status_does_not_request_review_for_undetected_harnesses() {
    let temp = tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
        .current_dir(temp.path())
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", temp.path().join("fixture-home"))
        .args(["--json", "integrations", "status"])
        .output()
        .unwrap();
    assert_success("marker-free status", &output);
    let report = output_json("marker-free status", &output);
    for harness in ["codex", "claude-code"] {
        assert_ne!(
            record_by_id(&report["integrations"], harness)["state"],
            "needs-user-review"
        );
    }
    assert!(!temp.path().join(".tree-ring").exists());
}

#[test]
fn status_keeps_an_unconfigured_codex_bridge_in_review_after_init() {
    let temp = tempdir().unwrap();
    let project = temp.path().join("Existing Project");
    fs::create_dir_all(project.join(".codex")).unwrap();
    let instructions = "# Existing project instructions\nPreserve these rules.\n";
    fs::write(project.join("AGENTS.md"), instructions).unwrap();
    for args in [vec!["init"], vec!["integrations", "status", "--verbose"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
            .current_dir(&project)
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", temp.path().join("fixture-home"))
            .arg("--json")
            .args(&args)
            .output()
            .unwrap();
        assert_success("existing instructions", &output);
        let report = output_json("existing instructions", &output);
        let codex = record_by_id(&report["integrations"], "codex");
        assert_eq!(codex["state"], "needs-user-review");
        assert_eq!(
            fs::read_to_string(project.join("AGENTS.md")).unwrap(),
            instructions
        );
        assert!(!project.join(".codex/hooks.json").exists());
    }
}

#[test]
fn installed_plugin_uses_emitted_identity_after_an_instruction_conflict() {
    let temp = tempdir().unwrap();
    let project = temp.path().join("Existing Project");
    fs::create_dir(&project).unwrap();
    let plugin = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../plugins/tree-ring-memory/hooks/codex-hook.sh");
    let run = |bin: &Path, args: &[&str], payload: Value| {
        let mut cmd = Command::new(bin);
        cmd.current_dir(&project)
            .args(args)
            .env("HOME", temp.path())
            .env("PATH", "/usr/bin:/bin");
        let output = hook_output(cmd, &payload);
        assert_success("plugin lifecycle", &output);
        output
    };
    let cli = |args: &[&str]| {
        output_json(
            "cli",
            &run(Path::new(env!("CARGO_BIN_EXE_tree-ring")), args, json!({})),
        )
    };
    assert_eq!(cli(&["--json", "doctor"])["state"], "uninitialized");
    assert!(!project.join(".tree-ring").exists());
    fs::write(project.join("AGENTS.md"), "# Keep this contract").unwrap();
    cli(&["--json", "init"]);
    let old = fs::read(project.join(".tree-ring/activation.json")).unwrap();
    for dry_run in [true, false] {
        let mut args = vec![
            "--json",
            "integrations",
            "enable-plugin",
            "--harness",
            "codex",
        ];
        if dry_run {
            args.push("--dry-run");
        }
        let response = cli(&args);
        assert_eq!(
            project.join(response["binding"].as_str().unwrap()).exists(),
            !dry_run
        );
    }
    assert_eq!(
        fs::read(project.join(".tree-ring/activation.json")).unwrap(),
        old
    );
    assert_eq!(
        fs::read_to_string(project.join("AGENTS.md")).unwrap(),
        "# Keep this contract"
    );
    fs::create_dir_all(project.join(".tree-ring/bin")).unwrap();
    symlink(
        env!("CARGO_BIN_EXE_tree-ring"),
        project.join(".tree-ring/bin/tree-ring"),
    )
    .unwrap();
    let hook = |event: &str, session: &str| {
        output_json(
            "plugin",
            &run(
                Path::new("/bin/sh"),
                &[plugin.to_str().unwrap()],
                json!({"cwd":project,"session_id":session,
            "hook_event_name":event,"stop_hook_active":false}),
            ),
        )
    };
    // Simulate an inactive checkout: the next real startup should catch up
    // without a write command, daemon or coordinator capability.
    let db = project.join(".tree-ring/memory.sqlite");
    let mut expired =
        tree_ring_memory_core::MemoryEvent::new("Short local note.", "temporary").unwrap();
    expired.project =
        tree_ring_memory_cli::activation::local_project_label(&project.join(".tree-ring")).unwrap();
    expired.scope = "project".into();
    expired.retention = "ephemeral".into();
    expired.created_at = "2020-01-01T12:00:00Z".into();
    expired.expires_at = Some("2020-01-08T12:00:00Z".into());
    tree_ring_memory_sqlite::SQLiteMemoryStore::open(&db)
        .unwrap()
        .put(&expired)
        .unwrap();
    assert_eq!(cli(&["--json", "lifecycle"])["deleted"], 1);
    let before = hook("SessionStart", "before");
    assert_eq!(cli(&["--json", "lifecycle"])["deleted"], 0);
    assert!(!before.to_string().contains("staged importer"));
    let checkpoint = hook("Stop", "before");
    let capture = checkpoint["reason"]
        .as_str()
        .unwrap()
        .lines()
        .nth(1)
        .unwrap()
        .replace("$SUMMARY", "Use the staged importer for region changes.");
    assert!(!capture.contains(['<', '>']));
    let saved = run(Path::new("/bin/sh"), &["-c", &capture], json!({}));
    let id = String::from_utf8(saved.stdout).unwrap();
    assert!(id.trim().starts_with("mem_"));
    for args in [
        vec![
            "--json",
            "remember",
            "Atlas uses UTC.",
            "--event-type",
            "decision",
            "--scope",
            "project",
        ],
        vec![
            "--json",
            "remember",
            "Alder uses parity.",
            "--event-type",
            "lesson",
        ],
    ] {
        assert_eq!(cli(&args)["scope"], "project");
    }
    let brief = hook("SessionStart", "after");
    let context = brief["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    for term in [
        id.trim(),
        "staged importer",
        "Atlas uses UTC",
        "Alder uses parity",
    ] {
        assert!(context.contains(term), "{context}");
    }
    let status = cli(&["doctor", "--json"]);
    assert_eq!(status["matched_project"], 3);
    assert_eq!(status["live_captures"], 1);
    assert_eq!(
        record_by_id(&status["integrations"], "codex")["state"],
        "active"
    );
    assert!(!status.to_string().contains("staged importer"));
    assert_eq!(
        fs::read_to_string(project.join(".tree-ring/.gitignore")).unwrap(),
        "*\n"
    );
}

#[test]
fn default_relative_root_initializes_from_the_project_root() {
    let temp = tempdir().unwrap();
    let project = temp.path().join("relative-default-root");
    let empty_path = temp.path().join("empty-path");
    fs::create_dir_all(project.join(".codex")).unwrap();
    fs::create_dir_all(&empty_path).unwrap();

    let output = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
        .current_dir(&project)
        .env("PATH", OsString::from(empty_path.as_os_str()))
        .env("HOME", project.join("fixture-home"))
        .env_remove("TREE_RING_AGENT_PROFILE")
        .env_remove("TREE_RING_WORKFLOW_ID")
        .env_remove("TREE_RING_SESSION_ID")
        .env_remove("TREE_RING_COORDINATOR_TOKEN")
        .arg("--json")
        .arg("init")
        .output()
        .unwrap();

    assert_success("default relative root init", &output);
    let report = output_json("default relative root init", &output);
    assert_eq!(report["ok"], true);
    assert_eq!(
        record_by_id(&report["integrations"], "codex")["state"],
        "configured-awaiting-proof"
    );
    assert!(project.join(".tree-ring/memory.sqlite").exists());
    assert!(project
        .join(".agents/skills/tree-ring-memory/SKILL.md")
        .exists());
    let codex_hooks = fs::read_to_string(project.join(".codex/hooks.json")).unwrap();
    assert!(codex_hooks.contains("SessionStart"));
    assert!(codex_hooks.contains("SubagentStart"));
    assert!(codex_hooks.contains("\"Stop\""));
    assert!(codex_hooks.contains("SubagentStop"));
    assert!(!codex_hooks.contains("UserPromptSubmit"));
    assert!(!codex_hooks.contains("SessionEnd"));

    let mut hook_child = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
        .current_dir(&project)
        .env("PATH", OsString::from(empty_path.as_os_str()))
        .env("HOME", project.join("fixture-home"))
        .arg("integrations")
        .args(["hook", "--harness", "codex", "--input-json-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(
        hook_child.stdin.take().unwrap(),
        &json!({
            "session_id": "hook-session",
            "cwd": project,
            "hook_event_name": "SessionStart",
            "source": "startup",
            "transcript_path": "/private/must-not-be-read.jsonl"
        }),
    )
    .unwrap();
    let hook = hook_child.wait_with_output().unwrap();
    assert_success("Codex lifecycle hook", &hook);
    let hook_json = output_json("Codex lifecycle hook", &hook);
    assert_eq!(
        hook_json["hookSpecificOutput"]["hookEventName"],
        "SessionStart"
    );
    assert!(hook_json["hookSpecificOutput"]["additionalContext"].is_string());

    let mut subagent_hook_child = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
        .current_dir(&project)
        .env("PATH", OsString::from(empty_path.as_os_str()))
        .env("HOME", project.join("fixture-home"))
        .arg("integrations")
        .args(["hook", "--harness", "codex", "--input-json-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(
        subagent_hook_child.stdin.take().unwrap(),
        &json!({
            "session_id": "hook-session",
            "cwd": project,
            "hook_event_name": "SubagentStart",
            "agent_id": "worker-1",
            "agent_type": "reviewer",
            "transcript_path": "/private/must-not-be-read.jsonl"
        }),
    )
    .unwrap();
    let subagent_hook = subagent_hook_child.wait_with_output().unwrap();
    assert_success("Codex subagent lifecycle hook", &subagent_hook);
    let subagent_hook_json = output_json("Codex subagent lifecycle hook", &subagent_hook);
    assert_eq!(
        subagent_hook_json["hookSpecificOutput"]["hookEventName"],
        "SubagentStart"
    );
    assert!(subagent_hook_json["hookSpecificOutput"]["additionalContext"].is_string());

    let mut stop_child = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
        .current_dir(&project)
        .env("PATH", OsString::from(empty_path.as_os_str()))
        .env("HOME", project.join("fixture-home"))
        .arg("integrations")
        .args(["hook", "--harness", "codex", "--input-json-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(
        stop_child.stdin.take().unwrap(),
        &json!({
            "session_id": "hook-session",
            "cwd": project,
            "hook_event_name": "Stop",
            "stop_hook_active": false,
            "last_assistant_message": "private output must stay opaque",
            "transcript_path": "/private/must-not-be-read.jsonl"
        }),
    )
    .unwrap();
    let stop = stop_child.wait_with_output().unwrap();
    assert_success("Codex stop checkpoint", &stop);
    let stop_json = output_json("Codex stop checkpoint", &stop);
    assert_eq!(stop_json["decision"], "block");
    assert!(stop_json["reason"]
        .as_str()
        .unwrap()
        .contains("\"$tree_ring\" --root "));
    assert!(stop_json["reason"].as_str().unwrap().contains(" capture "));
    assert!(!stop_json["reason"]
        .as_str()
        .unwrap()
        .contains("private output"));

    let capture = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
        .current_dir(&project)
        .env("PATH", OsString::from(empty_path.as_os_str()))
        .env("HOME", project.join("fixture-home"))
        .args([
            "--json",
            "capture",
            "Lifecycle capture stores only concise durable candidates.",
            "--event-type",
            "decision",
            "--ring",
            "cambium",
            "--project",
            "relative-default-root",
            "--agent-profile",
            "codex",
            "--workflow-id",
            "hook-session",
            "--session-id",
            "hook-session",
            "--operation-id",
            "auto-checkpoint-acceptance-1",
            "--source-ref",
            "agent-checkpoint:checkpoint-acceptance",
        ])
        .output()
        .unwrap();
    assert_success("strict automatic capture", &capture);
    let captured = output_json("strict automatic capture", &capture);
    assert_eq!(captured["scope"], "agent");
    assert_eq!(captured["agent_profile"], "codex");
    assert_eq!(captured["sensitivity"], "normal");
    assert!(captured["tags"]
        .as_array()
        .unwrap()
        .iter()
        .any(|tag| tag == "automatic-capture"));

    let preflight = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
        .current_dir(&project)
        .env("PATH", OsString::from(empty_path.as_os_str()))
        .env("HOME", project.join("fixture-home"))
        .env_remove("TREE_RING_AGENT_PROFILE")
        .env_remove("TREE_RING_WORKFLOW_ID")
        .env_remove("TREE_RING_SESSION_ID")
        .env_remove("TREE_RING_COORDINATOR_TOKEN")
        .arg("--json")
        .args([
            "integrations",
            "preflight",
            "--harness",
            "codex",
            "--agent-profile",
            "smoke-worker",
            "--workflow-id",
            "smoke-flow",
            "--session-id",
            "smoke-session",
        ])
        .output()
        .unwrap();
    assert_success("default relative root preflight", &preflight);
    assert_eq!(
        output_json("default relative root preflight", &preflight)["state"],
        "active"
    );

    let status = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
        .current_dir(&project)
        .env("PATH", OsString::from(empty_path.as_os_str()))
        .env("HOME", project.join("fixture-home"))
        .env_remove("TREE_RING_AGENT_PROFILE")
        .env_remove("TREE_RING_WORKFLOW_ID")
        .env_remove("TREE_RING_SESSION_ID")
        .env_remove("TREE_RING_COORDINATOR_TOKEN")
        .arg("--json")
        .args(["integrations", "status"])
        .output()
        .unwrap();
    assert_success("default relative root status", &status);
    let status_report = output_json("default relative root status", &status);
    assert_eq!(
        record_by_id(&status_report["integrations"], "codex")["state"],
        "active"
    );
}

#[test]
fn init_preflight_status_and_certify_prove_same_store_workers_without_private_receipt_data() {
    let temp = tempdir().unwrap();
    let project = temp.path().join(PROJECT_NAME);
    let empty_path = temp.path().join("empty-path");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&empty_path).unwrap();
    install_fixture_markers(&project);

    let root = project.join(".tree-ring");
    let init = tree_ring(&root, &project, &empty_path)
        .arg("init")
        .output()
        .unwrap();
    assert_success("canonical init", &init);
    let init_json = output_json("canonical init", &init);
    assert_eq!(init_json["ok"], true);
    assert_initial_states(&init_json["integrations"]);
    assert_manifest_contracts(&root);
    let before_proof_status = integration_status(&root, &project, &empty_path);
    assert_status_state(&before_proof_status, "agent-zero", "needs-plugin");
    let no_plugin_agent_zero = json!({
        "agent_profile": "agent-zero-worker",
        "workflow_id": WORKFLOW_ID,
        "session_id": "agent-zero-session"
    });
    let no_plugin_preflight = adapter_preflight_output(
        &root,
        &project,
        &empty_path,
        "agent-zero",
        "json",
        &no_plugin_agent_zero,
    );
    assert!(!no_plugin_preflight.status.success());
    assert!(String::from_utf8_lossy(&no_plugin_preflight.stderr)
        .contains("harness activation state is not eligible"));
    assert!(receipt_documents(&root).is_empty());

    seed_for_identity(
        &root,
        &project,
        &empty_path,
        "worker-a",
        WORKFLOW_ID,
        "codex-session-a",
        "seed-codex-a",
    );
    seed_for_identity(
        &root,
        &project,
        &empty_path,
        "worker-b",
        WORKFLOW_ID,
        "codex-session-b",
        "seed-codex-b",
    );
    seed_for_identity(
        &root,
        &project,
        &empty_path,
        "claude-code",
        "claude-session-b",
        "claude-session-b",
        "seed-claude-b",
    );
    seed_for_identity(
        &root,
        &project,
        &empty_path,
        "pi-worker-b",
        WORKFLOW_ID,
        "pi-session-b",
        "seed-pi-b",
    );

    let codex_a = codex_preflight(&root, &project, &empty_path, "worker-a", "codex-session-a");
    let codex_b = codex_preflight(&root, &project, &empty_path, "worker-b", "codex-session-b");
    assert_eq!(codex_a["state"], "active");
    assert_eq!(codex_b["state"], "active");
    assert!(codex_a["context"].as_str().unwrap().contains(SEEDED_MEMORY));
    assert!(codex_b["context"].as_str().unwrap().contains(SEEDED_MEMORY));
    assert_ne!(
        codex_a["receipt"]["receipt_id"],
        codex_b["receipt"]["receipt_id"]
    );
    assert_eq!(
        codex_a["receipt"]["store_id"],
        codex_b["receipt"]["store_id"]
    );

    let claude_input = json!({
        "session_id": "claude-session-b",
        "cwd": project,
        "agent_type": "claude-code",
        "transcript_path": "/ignored/by/adapter"
    });
    let claude = adapter_preflight(
        &root,
        &project,
        &empty_path,
        "claude-code",
        "claude-session-start",
        &claude_input,
    );
    assert!(claude["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap()
        .contains(SEEDED_MEMORY));

    let pi_input = json!({
        "agent_profile": "pi-worker-b",
        "workflow_id": WORKFLOW_ID,
        "session_id": "pi-session-b",
        "task_hint": RAW_TASK_HINT
    });
    let pi = adapter_preflight(
        &root,
        &project,
        &empty_path,
        "pi",
        "pi-before-agent-start",
        &pi_input,
    );
    assert_eq!(pi["state"], "active");
    assert!(pi["context"].as_str().unwrap().contains(SEEDED_MEMORY));

    let before_agent_zero = receipt_documents(&root);
    let agent_zero_input = json!({
        "agent_profile": "agent-zero-worker",
        "workflow_id": WORKFLOW_ID,
        "session_id": "agent-zero-session",
        "capability": CAPABILITY_SENTINEL
    });
    let rejected = adapter_preflight_output(
        &root,
        &project,
        &empty_path,
        "agent-zero",
        "json",
        &agent_zero_input,
    );
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("forbidden field"));
    assert_eq!(receipt_documents(&root), before_agent_zero);

    let receipts = receipt_documents(&root);
    assert_eq!(receipts.len(), 4);
    let persisted = receipts
        .values()
        .map(|document| serde_json::from_str::<Value>(document).unwrap())
        .collect::<Vec<_>>();
    let codex_receipts = persisted
        .iter()
        .filter(|receipt| receipt["harness_id"] == "codex")
        .collect::<Vec<_>>();
    assert_eq!(codex_receipts.len(), 2);
    assert_ne!(
        codex_receipts[0]["session"]["session_id"],
        codex_receipts[1]["session"]["session_id"]
    );
    assert_ne!(
        codex_receipts[0]["worker_key_fingerprint"],
        codex_receipts[1]["worker_key_fingerprint"]
    );
    let store_ids = persisted
        .iter()
        .map(|receipt| receipt["store_id"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        store_ids.len(),
        1,
        "all proven harnesses use one canonical store"
    );
    for document in receipts.values() {
        for forbidden in [
            SEEDED_MEMORY,
            RAW_TASK_HINT,
            CAPABILITY_SENTINEL,
            "transcript_path",
        ] {
            assert!(!document.contains(forbidden), "receipt leaked {forbidden}");
        }
        let receipt: Value = serde_json::from_str(document).unwrap();
        assert!(receipt.get("task_hint").is_none());
        assert!(receipt.get("capability").is_none());
        assert!(receipt.get("capabilities").is_none());
    }

    let status = integration_status(&root, &project, &empty_path);
    assert_status_state(&status, "codex", "active");
    assert_status_state(&status, "claude-code", "active");
    assert_status_state(&status, "pi", "active");
    assert_status_state(&status, "agent-zero", "needs-plugin");

    let evidence = temp.path().join("evidence");
    let certification = tree_ring(&root, &project, &empty_path)
        .arg("integrations")
        .arg("certify")
        .arg("--source-root")
        .arg(&project)
        .arg("--out-dir")
        .arg(&evidence)
        .output()
        .unwrap();
    assert_success("certify", &certification);
    let certification = output_json("certify", &certification);
    for id in ["codex", "claude-code", "pi"] {
        let record = record_by_id(&certification["report"]["records"], id);
        assert_eq!(record["status"], "pass", "{id}: {record}");
        assert_eq!(record["activation"]["state"], "active", "{id}");
        assert_eq!(record["activation"]["store_id_matches"], true, "{id}");
    }
    let agent_zero = record_by_id(&certification["report"]["records"], "agent-zero");
    assert_eq!(agent_zero["status"], "skip");
    assert_eq!(agent_zero["activation"]["state"], "needs-plugin");
}

#[test]
fn agent_zero_plugin_descriptor_bootstraps_passive_binding_then_receipt_backed_active_status() {
    let temp = tempdir().unwrap();
    let project = temp.path().join("agent-zero-project");
    let empty_path = temp.path().join("empty-path");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&empty_path).unwrap();
    let descriptor = install_agent_zero_plugin(temp.path());
    let root = project.join(".tree-ring");

    let init = tree_ring(&root, &project, &empty_path)
        .env("TREE_RING_AGENT_ZERO_PLUGIN_MANIFEST", &descriptor)
        .arg("init")
        .output()
        .unwrap();
    assert_success("Agent Zero descriptor init", &init);
    let init = output_json("Agent Zero descriptor init", &init);
    assert_eq!(
        record_by_id(&init["integrations"], "agent-zero")["state"],
        "configured-awaiting-proof"
    );

    let activation = &manifest(&root)["harnesses"]["agent-zero"];
    assert_eq!(activation["state"], "needs-plugin");
    assert_eq!(
        activation["bridge_path"],
        ".tree-ring/activation/agent-zero.json"
    );
    assert!(root.join("activation/agent-zero.json").is_file());

    // Re-running init is a no-replacement operation over the owned passive
    // binding, so an already initialized project remains usable.
    let repeat_init = tree_ring(&root, &project, &empty_path)
        .env("TREE_RING_AGENT_ZERO_PLUGIN_MANIFEST", &descriptor)
        .arg("init")
        .output()
        .unwrap();
    assert_success("repeat Agent Zero descriptor init", &repeat_init);
    assert_eq!(
        record_by_id(
            &output_json("repeat Agent Zero descriptor init", &repeat_init)["integrations"],
            "agent-zero"
        )["state"],
        "configured-awaiting-proof"
    );

    let configured =
        integration_status_with_agent_zero_plugin(&root, &project, &empty_path, &descriptor);
    assert_status_state(&configured, "agent-zero", "configured-awaiting-proof");

    let input = json!({
        "agent_profile": "agent-zero-worker",
        "workflow_id": "agent-zero-flow",
        "session_id": "agent-zero-session"
    });
    let preflight =
        agent_zero_preflight_with_plugin(&root, &project, &empty_path, &descriptor, &input);
    assert_eq!(preflight["state"], "active");

    let active =
        integration_status_with_agent_zero_plugin(&root, &project, &empty_path, &descriptor);
    assert_status_state(&active, "agent-zero", "active");

    // A receipt cannot keep Agent Zero active after the separately installed
    // plugin is disabled: status must return to the passive needs-plugin
    // state until a live compatible descriptor is available again.
    fs::write(
        &descriptor,
        r#"{"schema_version":1,"kind":"tree-ring-agent-zero-plugin-capability","plugin_id":"tree_ring_memory","plugin_version":"3.2.0","activation_protocol_version":1,"tree_ring_version":{"min":"0.15.3","minor":"0.15"},"enabled":false}"#,
    )
    .unwrap();
    let disabled =
        integration_status_with_agent_zero_plugin(&root, &project, &empty_path, &descriptor);
    assert_status_state(&disabled, "agent-zero", "needs-plugin");
}

#[test]
fn alternate_memory_root_is_active_isolated_without_copying_or_mutating_canonical_store() {
    let temp = tempdir().unwrap();
    let project = temp.path().join(PROJECT_NAME);
    let empty_path = temp.path().join("empty-path");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&empty_path).unwrap();
    install_fixture_markers(&project);

    let canonical = project.join(".tree-ring");
    let init = tree_ring(&canonical, &project, &empty_path)
        .arg("init")
        .output()
        .unwrap();
    assert_success("canonical init", &init);
    codex_preflight(
        &canonical,
        &project,
        &empty_path,
        "canonical-worker",
        "canonical-session",
    );
    let canonical_manifest_before = fs::read(canonical.join("activation.json")).unwrap();
    let canonical_sqlite_before = fs::read(canonical.join("memory.sqlite")).unwrap();
    let canonical_receipts_before = receipt_documents(&canonical);
    let canonical_store_id = manifest(&canonical)["store_id"]
        .as_str()
        .unwrap()
        .to_string();

    let isolated_project = temp.path().join("isolated-store");
    fs::create_dir_all(isolated_project.join(".codex")).unwrap();
    let isolated = isolated_project.join(".tree-ring");
    let init = tree_ring(&isolated, &isolated_project, &empty_path)
        .arg("init")
        .output()
        .unwrap();
    assert_success("isolated init", &init);
    let isolated_store_id = manifest(&isolated)["store_id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(isolated_store_id, canonical_store_id);

    let canonical_meta = fs::metadata(canonical.join("memory.sqlite")).unwrap();
    let isolated_meta = fs::metadata(isolated.join("memory.sqlite")).unwrap();
    assert_ne!(
        (canonical_meta.dev(), canonical_meta.ino()),
        (isolated_meta.dev(), isolated_meta.ino()),
        "isolated init must create an independent store, not copy or link canonical SQLite"
    );

    let isolated_preflight = codex_isolated_preflight(
        &isolated,
        &isolated_project,
        &project,
        &empty_path,
        "isolated-worker",
        "isolated-session",
    );
    assert_eq!(isolated_preflight["state"], "active-isolated");
    let isolated_output = serde_json::to_string(&isolated_preflight).unwrap();
    for private_path in [&project, &isolated_project] {
        assert!(!isolated_output.contains(private_path.to_string_lossy().as_ref()));
    }

    assert_eq!(
        fs::read(canonical.join("activation.json")).unwrap(),
        canonical_manifest_before
    );
    assert_eq!(
        fs::read(canonical.join("memory.sqlite")).unwrap(),
        canonical_sqlite_before
    );
    assert_eq!(receipt_documents(&canonical), canonical_receipts_before);
    assert_eq!(receipt_documents(&isolated).len(), 1);
}

#[test]
fn live_harness_detection_requires_opt_in_and_explicit_executables() {
    if std::env::var("TREE_RING_LIVE_HARNESS_TESTS").as_deref() != Ok("1") {
        return;
    }

    let temp = tempdir().unwrap();
    let project = temp.path().join(PROJECT_NAME);
    let explicit_bin = temp.path().join("explicit-bin");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&explicit_bin).unwrap();
    install_fixture_markers(&project);

    let mut explicitly_available = BTreeSet::new();
    for fixture in fixtures().into_values() {
        let id = fixture["harness_id"].as_str().unwrap();
        let env_name = fixture["live_executable_env"].as_str().unwrap();
        let Ok(candidate) = std::env::var(env_name) else {
            continue;
        };
        let candidate = PathBuf::from(candidate);
        if !candidate.is_absolute() || !candidate.is_file() {
            continue;
        }
        let command_name = match id {
            "claude-code" => "claude",
            "agent-zero" => "agent-zero",
            other => other,
        };
        symlink(&candidate, explicit_bin.join(command_name)).unwrap();
        explicitly_available.insert(id.to_string());
    }

    let root = project.join(".tree-ring");
    let init = tree_ring(&root, &project, &explicit_bin)
        .arg("init")
        .output()
        .unwrap();
    assert_success("live-mode init", &init);
    let output = tree_ring(&root, &project, &explicit_bin)
        .arg("integrations")
        .arg("certify")
        .arg("--source-root")
        .arg(&project)
        .arg("--out-dir")
        .arg(temp.path().join("live-evidence"))
        .arg("--live")
        .output()
        .unwrap();
    assert_success("live-mode certification", &output);
    let report = output_json("live-mode certification", &output);
    for fixture in fixtures().into_values() {
        let id = fixture["harness_id"].as_str().unwrap();
        if explicitly_available.contains(id) {
            continue;
        }
        let record = record_by_id(&report["report"]["records"], id);
        assert_eq!(record["status"], "skip", "{id}: {record}");
        assert_eq!(
            record["activation"]["diagnostic"], "not installed locally",
            "{id}: {record}"
        );
    }
}

fn fixtures() -> BTreeMap<String, Value> {
    FIXTURE_TEXTS
        .iter()
        .map(|text| {
            let fixture: Value = serde_json::from_str(text).unwrap();
            (fixture["harness_id"].as_str().unwrap().to_string(), fixture)
        })
        .collect()
}

fn strings(value: &Value) -> Vec<&str> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry.as_str().unwrap())
        .collect()
}

fn install_fixture_markers(project: &Path) {
    for fixture in fixtures().into_values() {
        for marker in strings(&fixture["marker_paths"]) {
            fs::create_dir_all(project.join(marker)).unwrap();
        }
    }
}

fn assert_initial_states(integrations: &Value) {
    for fixture in fixtures().into_values() {
        let id = fixture["harness_id"].as_str().unwrap();
        let integration = record_by_id(integrations, id);
        assert_eq!(
            integration["state"], fixture["expected_activation_state_before_proof"],
            "{id}: {integration}"
        );
    }
}

fn assert_manifest_contracts(root: &Path) {
    let manifest = manifest(root);
    for fixture in fixtures().into_values() {
        let id = fixture["harness_id"].as_str().unwrap();
        let activation = manifest["harnesses"]
            .get(id)
            .unwrap_or_else(|| panic!("missing manifest contract for {id}"));
        assert_eq!(
            activation["adapter_version"], fixture["adapter_version"],
            "{id}"
        );
        assert_eq!(
            activation["state"], fixture["expected_activation_state_before_proof"],
            "{id}"
        );
        let actual_paths = activation["owned_files"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(
                activation["managed_blocks"]
                    .as_array()
                    .into_iter()
                    .flatten(),
            )
            .map(|owned| owned["path"].as_str().unwrap())
            .collect::<BTreeSet<_>>();
        let expected_paths = strings(&fixture["expected_bridge_paths"])
            .into_iter()
            .collect::<BTreeSet<_>>();
        assert_eq!(actual_paths, expected_paths, "{id}");
    }
}

fn manifest(root: &Path) -> Value {
    serde_json::from_slice(&fs::read(root.join("activation.json")).unwrap()).unwrap()
}

fn seed_for_identity(
    root: &Path,
    project: &Path,
    path: &Path,
    agent_profile: &str,
    workflow_id: &str,
    session_id: &str,
    operation_id: &str,
) {
    let output = tree_ring(root, project, path)
        .arg("remember")
        .arg(SEEDED_MEMORY)
        .arg("--event-type")
        .arg("lesson")
        .arg("--scope")
        .arg("project")
        .arg("--project")
        .arg(PROJECT_NAME)
        .arg("--agent-profile")
        .arg(agent_profile)
        .arg("--workflow-id")
        .arg(workflow_id)
        .arg("--session-id")
        .arg(session_id)
        .arg("--operation-id")
        .arg(operation_id)
        .arg("--source-ref")
        .arg(format!("fixture://harness-activation/{operation_id}"))
        .output()
        .unwrap();
    assert_success(operation_id, &output);
}

fn codex_preflight(root: &Path, project: &Path, path: &Path, worker: &str, session: &str) -> Value {
    let output = tree_ring(root, project, path)
        .env("TREE_RING_COORDINATOR_TOKEN", CAPABILITY_SENTINEL)
        .arg("integrations")
        .arg("preflight")
        .arg("--harness")
        .arg("codex")
        .arg("--agent-profile")
        .arg(worker)
        .arg("--workflow-id")
        .arg(WORKFLOW_ID)
        .arg("--session-id")
        .arg(session)
        .output()
        .unwrap();
    assert_success("Codex preflight", &output);
    output_json("Codex preflight", &output)
}

fn codex_isolated_preflight(
    root: &Path,
    selected_project: &Path,
    canonical_project: &Path,
    path: &Path,
    worker: &str,
    session: &str,
) -> Value {
    let output = tree_ring(root, selected_project, path)
        .arg("integrations")
        .arg("preflight")
        .arg("--harness")
        .arg("codex")
        .arg("--canonical-project-root")
        .arg(canonical_project)
        .arg("--agent-profile")
        .arg(worker)
        .arg("--workflow-id")
        .arg(WORKFLOW_ID)
        .arg("--session-id")
        .arg(session)
        .output()
        .unwrap();
    assert_success("isolated Codex preflight", &output);
    output_json("isolated Codex preflight", &output)
}

fn adapter_preflight(
    root: &Path,
    project: &Path,
    path: &Path,
    harness: &str,
    context_format: &str,
    input: &Value,
) -> Value {
    let output = adapter_preflight_output(root, project, path, harness, context_format, input);
    assert_success(&format!("{harness} preflight"), &output);
    output_json(&format!("{harness} preflight"), &output)
}

fn adapter_preflight_output(
    root: &Path,
    project: &Path,
    path: &Path,
    harness: &str,
    context_format: &str,
    input: &Value,
) -> Output {
    let mut command = tree_ring(root, project, path);
    command
        .arg("integrations")
        .arg("preflight")
        .arg("--harness")
        .arg(harness)
        .arg("--input-json-stdin")
        .arg("--context-format")
        .arg(context_format)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(serde_json::to_string(input).unwrap().as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn integration_status(root: &Path, project: &Path, path: &Path) -> Value {
    let output = tree_ring(root, project, path)
        .arg("integrations")
        .arg("status")
        .arg("--source-root")
        .arg(project)
        .arg("--verbose")
        .output()
        .unwrap();
    assert_success("integration status", &output);
    output_json("integration status", &output)
}

fn integration_status_with_agent_zero_plugin(
    root: &Path,
    project: &Path,
    path: &Path,
    descriptor: &Path,
) -> Value {
    let output = tree_ring(root, project, path)
        .env("TREE_RING_AGENT_ZERO_PLUGIN_MANIFEST", descriptor)
        .arg("integrations")
        .arg("status")
        .arg("--source-root")
        .arg(project)
        .arg("--verbose")
        .output()
        .unwrap();
    assert_success("Agent Zero descriptor status", &output);
    output_json("Agent Zero descriptor status", &output)
}

fn agent_zero_preflight_with_plugin(
    root: &Path,
    project: &Path,
    path: &Path,
    descriptor: &Path,
    input: &Value,
) -> Value {
    let mut command = tree_ring(root, project, path);
    command
        .env("TREE_RING_AGENT_ZERO_PLUGIN_MANIFEST", descriptor)
        .arg("integrations")
        .arg("preflight")
        .arg("--harness")
        .arg("agent-zero")
        .arg("--input-json-stdin")
        .arg("--context-format")
        .arg("json")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(serde_json::to_string(input).unwrap().as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert_success("Agent Zero descriptor preflight", &output);
    output_json("Agent Zero descriptor preflight", &output)
}

fn install_agent_zero_plugin(base: &Path) -> PathBuf {
    let plugin = base.join("installed-agent-zero-plugin");
    fs::create_dir_all(&plugin).unwrap();
    fs::write(
        plugin.join("plugin.yaml"),
        "name: tree_ring_memory\nversion: 3.4.0\n",
    )
    .unwrap();
    let descriptor = plugin.join("activation-capability.json");
    fs::write(
        &descriptor,
        r#"{"schema_version":1,"kind":"tree-ring-agent-zero-plugin-capability","plugin_id":"tree_ring_memory","plugin_version":"3.4.0","activation_protocol_version":1,"tree_ring_version":{"min":"0.15.5","minor":"0.15"},"enabled":true}"#,
    )
    .unwrap();
    descriptor
}

fn assert_status_state(status: &Value, harness: &str, expected: &str) {
    let entry = record_by_id(&status["integrations"], harness);
    assert_eq!(entry["state"], expected, "{harness}: {entry}");
}

fn record_by_id<'a>(records: &'a Value, id: &str) -> &'a Value {
    records
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["harness_id"] == id || entry["id"] == id)
        .unwrap_or_else(|| panic!("missing record for {id}: {records}"))
}

fn receipt_documents(root: &Path) -> BTreeMap<PathBuf, String> {
    fn collect(directory: &Path, root: &Path, output: &mut BTreeMap<PathBuf, String>) {
        let Ok(entries) = fs::read_dir(directory) else {
            return;
        };
        for entry in entries {
            let path = entry.unwrap().path();
            if path.is_dir() {
                collect(&path, root, output);
            } else if path.extension() == Some(OsStr::new("json")) {
                output.insert(
                    path.strip_prefix(root).unwrap().to_path_buf(),
                    fs::read_to_string(path).unwrap(),
                );
            }
        }
    }

    let mut documents = BTreeMap::new();
    collect(&root.join("activation/receipts"), root, &mut documents);
    documents
}

fn tree_ring(root: &Path, project: &Path, path: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_tree-ring"));
    command
        .current_dir(project)
        .env("PATH", OsString::from(path.as_os_str()))
        .env("HOME", project.join("fixture-home"))
        .env_remove("TREE_RING_AGENT_PROFILE")
        .env_remove("TREE_RING_WORKFLOW_ID")
        .env_remove("TREE_RING_SESSION_ID")
        .env_remove("TREE_RING_COORDINATOR_TOKEN")
        .arg("--root")
        .arg(root)
        .arg("--json");
    command
}

fn output_json(context: &str, output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{context} did not emit JSON: {error}; stdout={}; stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn assert_success(context: &str, output: &Output) {
    assert!(
        output.status.success(),
        "{context} failed with {:?}; stdout={}; stderr={}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a0lite_requires_opt_in_and_uses_scoped_receipts_and_strict_capture() {
    let temp = tempdir().unwrap();
    let project = temp.path().join("Lite Workspace");
    fs::create_dir_all(project.join(".a0lite")).unwrap();
    let run = |args: &[&str], input: Value| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tree-ring"));
        cmd.current_dir(&project)
            .arg("--json")
            .args(args)
            .env("HOME", temp.path())
            .env("PATH", "/usr/bin:/bin");
        hook_output(cmd, &input)
    };
    let cli = |args: &[&str]| {
        let output = run(args, json!({}));
        assert_success("CLI", &output);
        output_json("CLI", &output)
    };
    let hook = |event: Value| {
        run(
            &[
                "integrations",
                "hook",
                "--harness",
                "a0lite",
                "--input-json-stdin",
            ],
            json!({"chat":"0123456789abcdef0123456789abcdef","event":event}),
        )
    };
    let start = || hook(json!({"type":"SessionStart"}));
    let absent = start();
    assert_success("absent", &absent);
    assert!(absent.stdout.is_empty() && !project.join(".tree-ring").exists());
    cli(&["init"]);
    let store = project.join(".tree-ring");
    let manifest = fs::read(store.join("activation.json")).unwrap();
    assert_status_state(&cli(&["doctor"]), "a0lite", "needs-plugin");
    let binding = store.join("activation/a0lite-plugin.json");
    cli(&[
        "integrations",
        "enable-plugin",
        "--harness",
        "a0lite",
        "--dry-run",
    ]);
    assert!(!binding.exists());
    assert!(!start().status.success());
    for _ in 0..2 {
        cli(&["integrations", "enable-plugin", "--harness", "a0lite"]);
    }
    assert_eq!(manifest, fs::read(store.join("activation.json")).unwrap());
    assert_status_state(&cli(&["doctor"]), "a0lite", "configured-awaiting-proof");
    assert!(!hook(json!({"type":"SessionStart", "prompt":"ignored"}))
        .status
        .success());
    let brief = output_json("start", &start());
    assert_eq!(brief["state"], "active");
    assert_eq!(brief["receipt"]["harness_id"], "a0lite");
    assert_eq!(brief["receipt"]["result_count"], 0);
    let capture = json!({"type":"Capture", "slot":1, "checkpoint":"345ed215-2bd1-4fda-98cb-7136e09e69ca",
        "event_type":"decision", "summary":"Orchard uses blue widgets."});
    for (field, invalid) in [
        ("slot", json!(4)),
        ("agent_profile", json!("codex")),
        ("summary", json!("private diagnosis")),
        ("summary", json!("multi\nline")),
        ("event_type", json!("heartwood")),
    ] {
        let mut bad = capture.clone();
        bad[field] = invalid;
        assert!(!hook(bad).status.success(), "accepted {field}");
    }
    assert_eq!(
        output_json("capture", &hook(capture.clone()))["created"],
        true
    );
    assert_eq!(
        output_json("retry", &hook(capture.clone()))["created"],
        false
    );
    let query = || hook(json!({"type":"Recall", "query":"orchard"}));
    let result = output_json("recall", &query());
    assert!(result["context"]
        .as_str()
        .unwrap()
        .contains("Orchard uses blue widgets"));
    let status = cli(&["doctor"]);
    assert_status_state(&status, "a0lite", "active");
    assert_eq!(status["live_captures"], 1);
    assert_eq!(
        record_by_id(&status["integrations"], "a0lite")["last_recall_result_count"],
        0
    );
    assert!(!receipt_documents(&store)
        .values()
        .any(|s| s.contains("Orchard")));
    let lifecycle = || hook(json!({"type":"Lifecycle"}));
    assert!(!hook(json!({"type":"Lifecycle","project":"other"}))
        .status
        .success());
    let db = store.join("memory.sqlite");
    let mut connection = tree_ring_memory_sqlite::SQLiteMemoryStore::open(&db).unwrap();
    let mut event = connection.list_all(false).unwrap().pop().unwrap();
    event.created_at = "2020-01-01T12:00:00Z".into();
    connection.put(&event).unwrap();
    let growth = output_json("maintenance", &lifecycle());
    assert_eq!(growth["inner"], 1);
    assert_eq!(growth["summaries"], 1);
    assert!(!growth.to_string().contains("Orchard"));
    assert_eq!(output_json("retry", &lifecycle())["status"], "current");
    assert_eq!(
        output_json("capture retry", &hook(capture.clone()))["created"],
        false
    );
    let mut temporary = capture.clone();
    temporary["event_type"] = json!("temporary");
    temporary["slot"] = json!(2);
    let created = output_json("temporary", &hook(temporary.clone()));
    assert_eq!(
        output_json("temporary retry", &hook(temporary))["created"],
        false
    );
    let note = connection
        .get(created["id"].as_str().unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(note.retention, "ephemeral");
    assert_eq!(
        note.expires_at,
        tree_ring_memory_core::maintenance::temporary_expiry(&note.created_at)
    );
    fs::write(&binding, b"{}").unwrap();
    assert!(!lifecycle().status.success());
    assert!(!start().status.success() && !query().status.success());
    fs::remove_file(binding).unwrap();
    assert!(!hook(capture).status.success());
    assert_status_state(&cli(&["doctor"]), "a0lite", "needs-plugin");
}

#[test]
fn lifecycle_preview_is_read_only_and_explicit_apply_rechecks_the_store() {
    let temp = tempdir().unwrap();
    let run = |args: &[&str]| {
        let output = Command::new(env!("CARGO_BIN_EXE_tree-ring"))
            .current_dir(temp.path())
            .env_clear()
            .env("HOME", temp.path())
            .env("PATH", "/usr/bin:/bin")
            .env("TREE_RING_AUTO_MAINTAIN", "0")
            .arg("--json")
            .args(args)
            .output()
            .unwrap();
        assert_success("lifecycle", &output);
        output_json("lifecycle", &output)
    };
    let mut store = tree_ring_memory_sqlite::SQLiteMemoryStore::open(
        temp.path().join(".tree-ring/memory.sqlite"),
    )
    .unwrap();
    let mut event = tree_ring_memory_core::MemoryEvent::new("Check the labels.", "lesson").unwrap();
    event.created_at = (chrono::Utc::now() - chrono::Duration::days(9)).to_rfc3339();
    store.put(&event).unwrap();
    for (kind, ring) in [
        ("warning", "scar"),
        ("seed", "seed"),
        ("decision", "cambium"),
    ] {
        assert_eq!(
            run(&["remember", "Check fruit quality.", "--event-type", kind])["ring"],
            ring
        );
    }
    assert_eq!(run(&["lifecycle"])["outer"], 1);
    assert_eq!(store.get(&event.id).unwrap().unwrap().ring, "cambium");
    assert_eq!(run(&["lifecycle", "--apply"])["outer"], 1);
    assert_eq!(store.get(&event.id).unwrap().unwrap().ring, "outer");
    assert_eq!(run(&["lifecycle", "--apply"])["outer"], 0);
}
