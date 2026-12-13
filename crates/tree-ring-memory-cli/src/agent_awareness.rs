use serde::Serialize;
use std::borrow::Cow;
use std::fs;
use std::path::{Path, PathBuf};

const SKILL_TEMPLATE: &str = include_str!("../../../skills/tree-ring-memory/SKILL.md");
const DOX_TEMPLATE: &str = include_str!("../../../templates/dox/AGENTS.md");
const AGENT_HEADER: &str = "# Tree Ring Memory Agent Instructions";
const CLI_HEADER: &str = "# Tree Ring Memory CLI Quick Reference";
const SKILL_FRONT_MATTER_MARKER: &str = "name: tree-ring-memory";
const AGENT_QUALITY_GATES_HEADING: &str = "## Memory Quality Gates";
const AGENT_QUALITY_GATES_ANCHOR: &str = "## DOX Integration";
const AGENT_POLICY_HEADING: &str = "## Coordinated Write Policy";
const AGENT_POLICY_ANCHOR: &str = "## Memory Quality Gates";
const CLI_QUALITY_GATES_HEADING: &str = "Memory quality gates:";
const CLI_QUALITY_GATES_ANCHOR: &str = "Safety rules:";
const CLI_POLICY_HEADING: &str = "Coordinated write policy:";
const CLI_POLICY_ANCHOR: &str = "Memory quality gates:";
const SKILL_QUALITY_GATES_HEADING: &str = "## Memory Quality Gates";
const SKILL_QUALITY_GATES_ANCHOR: &str = "## Ring Selection";
const SKILL_POLICY_HEADING: &str = "## Coordinated Write Policy";
const SKILL_POLICY_ANCHOR: &str = "## Agent-Mediated Updates";
const AGENT_RUNTIME_HEADING: &str = "## Local Runtime Bootstrap And Updates";
const AGENT_RUNTIME_ANCHOR: &str = "## Harness Bridges";
const SKILL_RUNTIME_HEADING: &str = "## Runtime Bootstrap And Updates";
const SKILL_RUNTIME_ANCHOR: &str = "## When To Recall";
const SKILL_DOX_COMPAT_HEADING: &str = "## DOX Persistence Compatibility";
const SKILL_DOX_COMPAT_ANCHOR: &str = "## Harness Activation";
const CLI_RUNTIME_HEADING: &str = "Runtime bootstrap and updates:";
const CLI_RUNTIME_ANCHOR: &str = "Core commands:";
const PREFLIGHT_HEADING: &str = "## Harness Preflight";
const AGENT_CAPTURE_HEADING: &str = "## Automatic Capture Checkpoint";
const SKILL_CAPTURE_HEADING: &str = "## Automatic Capture Checkpoint";
const CLI_CAPTURE_HEADING: &str = "Automatic capture checkpoint:";
const PREFLIGHT_GUIDANCE: &str = r#"## Harness Preflight

Before substantive project work in a new harness session, read this canonical
guidance and run the project-local preflight with harness-derived identity:

```bash
tree-ring --root .tree-ring integrations preflight --harness codex --agent-profile <worker> --workflow-id <workflow> --session-id <session> --context-format json
```

If adapter preflight is unavailable, use the safe fallback
`tree-ring --root .tree-ring recall "project startup constraints"`; this
fallback is useful context but does not create activation proof. A matching
receipt proves that scoped preflight recall ran for that session. It does not
prove durable memory creation and is not an adversarial security boundary.

"#;
const CLI_REFERENCE: &str = r#"# Tree Ring Memory CLI Quick Reference

Tree Ring Memory is a local-first memory lifecycle layer for AI agents.

Use memory deliberately:

- recall before substantial project work
- remember durable decisions, lessons, warnings, and user preferences
- use scars for failures that should not be repeated
- use seeds for future work and hypotheses
- forget, redact, or supersede stale or sensitive memory

Runtime bootstrap and updates:

- Resolve the real project root before initialization. Never initialize a plugin cache, package directory, home directory, or incidental working directory.
- Prefer `<project-root>/.tree-ring/bin/tree-ring` when present; otherwise use the active `tree-ring` on `PATH`.
- With existing user authorization for setup, download the official version-pinned `v0.15.0/install.sh` installer to a temporary file, verify its SHA-256 is `ef0d5eb8f09cbe2e4c3abe80ee9a98a56759c89ad4ddd103d6c68314cd653ade`, inspect it, and run `sh <verified-installer-path> --project --init --release latest --no-animation` from the project root. Never pipe a network response directly to a shell. Otherwise obtain permission before downloading or installing software.
- Use `tree-ring --root .tree-ring init` for a global CLI or `.tree-ring/bin/tree-ring --root .tree-ring init` for a project-local CLI. Verify that `memory.sqlite`, `AGENTS.md`, `SKILL.md`, and `CLI.md` are under the intended project.
- `tree-ring update --check` is read-only. Run `tree-ring update` only with update authorization; it preserves the active installation scope and verifies official release assets. Re-run project initialization afterward to backfill managed guidance.
- A pre-0.15 CLI must be upgraded with its existing package manager or install prefix. Check `command -v tree-ring` and `which -a tree-ring` so an old binary does not shadow the update.

Core commands:

```bash
tree-ring init
tree-ring update --check
tree-ring recall "project startup warnings"
tree-ring remember "Use project-scoped recall before risky changes." --event-type lesson --scope project
tree-ring capture "Use bounded lifecycle checkpoints." --event-type decision --ring cambium --project example --agent-profile worker --workflow-id workflow --session-id session --operation-id auto-checkpoint-1 --source-ref agent-checkpoint:checkpoint
tree-ring evidence "Snapshot invalidation fixed stale unread chat state." --outcome promoted --evidence-ref evals/chat-state/run-042 --score 0.91
tree-ring evidence "Aggressive caching caused stale multi-chat state." --outcome rejected --evidence-ref evals/cache-branch/run-013
tree-ring forget mem_example --mode redact --reason "remove sensitive detail"
tree-ring export --output memories.jsonl
tree-ring import memories.jsonl --dry-run
tree-ring audit --audit-type all
tree-ring consolidate --period-type manual --dry-run
tree-ring lifecycle
tree-ring maintain
tree-ring dox sync --source-root . --dry-run
tree-ring revolve sync --source-root revolve --dry-run
tree-ring integrations scan --source-root .
tree-ring policy status
tree-ring tui
```

Project bridge files:

- keep `.tree-ring/SKILL.md` and `.tree-ring/CLI.md` canonical
- point harness-native files at those generated references
- prefer project-level bridges over global bridges
- treat global bridges as explicit opt-in user configuration

Adapter rules:

- `tree-ring dox sync` summarizes `AGENTS.md` files and keeps source contracts authoritative.
- `tree-ring revolve sync` imports promoted, rejected, deferred, or observed evidence records without replacing Revolve/evaluation docs.
- `tree-ring evidence` records individual evaluated outcomes with an explicit source ref.
- Run adapter commands with `--dry-run` before writing memory.
- `tree-ring integrations scan` and `tree-ring integrations status` are read-only. Review `tree-ring integrations activate --harness <id> --dry-run` before configuring a bridge with `tree-ring integrations link --harness <id>`. Existing project instructions and bridge files are preserved; reconcile only the bounded Tree Ring references and hooks when review is required.

Multi-agent coordination:

- Give each worker a distinct `--agent-profile`, share one `--workflow-id`, and use a new `--session-id` for each execution attempt.
- Give every logical write a stable `--operation-id` and a durable `--source-ref`; exact retries return the original memory, while conflicting reuse fails closed.
- At fan-in, recall with the shared workflow/session and an explicit scope. Scope and identity fields partition and route local memory; they are not access-control boundaries.
- A shared SQLite root supports concurrent processes on one host and a local filesystem. Use per-host stores plus an explicit source-preserving fan-in for cross-host or network-filesystem workflows.

Coordinated write policy:

- Stores remain in backward-compatible Open mode until a coordinator explicitly runs `tree-ring policy enable --coordinator <label>`.
- Enable and rotate print a one-time capability. Put it only in `TREE_RING_COORDINATOR_TOKEN`; there is no token CLI flag, and Tree Ring never stores the plaintext capability. Do not paste it into an `export` command; set it with a history-safe, no-echo prompt supported by the current shell or approved secret-manager injection. Inject it only into coordinator processes and keep it unset for ordinary workers.
- In Coordinated mode, an ordinary worker may create only non-heartwood `scope=agent` memory whose `agent_profile` matches its `--agent-profile` or `TREE_RING_AGENT_PROFILE`.
- Shared or non-agent writes, heartwood, imports, DOX/Revolve persistence, consolidation, ring changes, supersede/delete/redact, and applied maintenance require the coordinator capability.
- `tree-ring policy status` and `tree-ring policy audit --limit 100` are read-only. Rotate with `tree-ring policy rotate --coordinator <label>` and return to Open mode with `tree-ring policy disable`; both require the current capability.
- This is operational write authorization in official Rust/CLI paths, not a read ACL or protection against an adversary who controls the local files or process environment.
- Before opening a pre-v0.13 store with a v0.13/schema-v3 binary, stop every Tree Ring process, checkpoint and back up the store, and upgrade every CLI, plugin, and bundled worker. Schema v3 fences memory inserts, updates, and deletes from old v0.12 writers; all mixed-version operation is unsupported. Roll back only by restoring the backup.

Automatic capture checkpoint:

- Maintained Codex and Claude lifecycle bridges enforce one checkpoint at `Stop` and `SubagentStop`; Agent Zero injects the same checkpoint contract through its native prompt lifecycle.
- Select zero to three concise durable normal-sensitivity candidates. Zero is correct for transient chatter, duplicates, unsupported claims, or work with no reusable outcome.
- Use `tree-ring capture` only with the lifecycle-supplied project, agent, workflow, session, indexed operation ID, and `agent-checkpoint:` source. The command fixes scope to `agent` and permits only cambium, scar, or seed candidates.
- Use only `tree-ring capture` for this automatic checkpoint. Manual `remember` and `evidence` remain separate surfaces and never bypass coordinated write policy.
- Never derive automatic memory from raw prompts, transcripts, or tool logs, and never start a background recorder.

Memory quality gates:

- Before substantial project work, recall project constraints, scars, user preferences, and unresolved seeds.
- Before risky changes, recall warnings and evidence-linked prior failures.
- Before repeating a workflow, recall prior errors and accepted procedures.
- Before closeout, recall recent decisions so memory updates do not contradict already-stored lessons.
- Before trusting memory, prefer source-linked, non-superseded, high-confidence results.
- Re-read source files, tests, explicit user instructions, DOX contracts, or Revolve evidence when memory conflicts with current sources.
- Before writing memory, reject transient planning chatter, duplicate wording, tool noise, and unsupported claims.
- Require evidence refs for promoted or rejected evaluated outcomes.
- Require user confirmation before creating or promoting broad cross-project heartwood.

Safety rules:

- Do not store secrets, credentials, private keys, or raw chain-of-thought.
- Prefer concise, source-linked summaries over transcript capture.
- Do not scrape chats or turn TUI event-stream pulses into durable memory without an explicit write command.
- Treat local source files, tests, explicit user instructions, and root `AGENTS.md` files as authoritative.
- When memory and source docs disagree, re-read source docs and update or forget stale memory.
"#;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct AgentAwarenessReport {
    pub created: Vec<PathBuf>,
    pub existing: Vec<PathBuf>,
}

pub fn ensure_agent_awareness(root: &Path) -> Result<AgentAwarenessReport, String> {
    fs::create_dir_all(root).map_err(|err| err.to_string())?;
    let mut report = AgentAwarenessReport {
        created: Vec::new(),
        existing: Vec::new(),
    };

    let agent_contract = agent_contract(root);
    write_if_missing_or_backfill(
        &root.join("AGENTS.md"),
        &agent_contract,
        &mut report,
        is_generated_agents_file,
        AGENT_QUALITY_GATES_HEADING,
        AGENT_QUALITY_GATES_ANCHOR,
        extract_section(
            &agent_contract,
            AGENT_QUALITY_GATES_HEADING,
            AGENT_QUALITY_GATES_ANCHOR,
        ),
    )?;
    write_if_missing_or_backfill(
        &root.join("SKILL.md"),
        SKILL_TEMPLATE,
        &mut report,
        is_generated_skill_file,
        SKILL_QUALITY_GATES_HEADING,
        SKILL_QUALITY_GATES_ANCHOR,
        extract_section(
            SKILL_TEMPLATE,
            SKILL_QUALITY_GATES_HEADING,
            SKILL_QUALITY_GATES_ANCHOR,
        ),
    )?;
    write_if_missing_or_backfill(
        &root.join("CLI.md"),
        CLI_REFERENCE,
        &mut report,
        is_generated_cli_file,
        CLI_QUALITY_GATES_HEADING,
        CLI_QUALITY_GATES_ANCHOR,
        extract_section(
            CLI_REFERENCE,
            CLI_QUALITY_GATES_HEADING,
            CLI_QUALITY_GATES_ANCHOR,
        ),
    )?;
    maybe_backfill_generated_file(
        &root.join("AGENTS.md"),
        is_generated_agents_file,
        AGENT_RUNTIME_HEADING,
        AGENT_RUNTIME_ANCHOR,
        extract_section(&agent_contract, AGENT_RUNTIME_HEADING, AGENT_RUNTIME_ANCHOR),
    )?;
    maybe_backfill_generated_file(
        &root.join("SKILL.md"),
        is_generated_skill_file,
        SKILL_RUNTIME_HEADING,
        SKILL_RUNTIME_ANCHOR,
        extract_section(SKILL_TEMPLATE, SKILL_RUNTIME_HEADING, SKILL_RUNTIME_ANCHOR),
    )?;
    maybe_backfill_generated_file(
        &root.join("SKILL.md"),
        is_generated_skill_file,
        SKILL_DOX_COMPAT_HEADING,
        SKILL_DOX_COMPAT_ANCHOR,
        extract_section(
            SKILL_TEMPLATE,
            SKILL_DOX_COMPAT_HEADING,
            SKILL_DOX_COMPAT_ANCHOR,
        ),
    )?;
    maybe_backfill_generated_file(
        &root.join("CLI.md"),
        is_generated_cli_file,
        CLI_RUNTIME_HEADING,
        CLI_RUNTIME_ANCHOR,
        extract_section(CLI_REFERENCE, CLI_RUNTIME_HEADING, CLI_RUNTIME_ANCHOR),
    )?;
    maybe_backfill_generated_file(
        &root.join("AGENTS.md"),
        is_generated_agents_file,
        AGENT_POLICY_HEADING,
        AGENT_POLICY_ANCHOR,
        extract_section(&agent_contract, AGENT_POLICY_HEADING, AGENT_POLICY_ANCHOR),
    )?;
    maybe_backfill_generated_file(
        &root.join("SKILL.md"),
        is_generated_skill_file,
        SKILL_POLICY_HEADING,
        SKILL_POLICY_ANCHOR,
        extract_section(SKILL_TEMPLATE, SKILL_POLICY_HEADING, SKILL_POLICY_ANCHOR),
    )?;
    maybe_backfill_generated_file(
        &root.join("CLI.md"),
        is_generated_cli_file,
        CLI_POLICY_HEADING,
        CLI_POLICY_ANCHOR,
        extract_section(CLI_REFERENCE, CLI_POLICY_HEADING, CLI_POLICY_ANCHOR),
    )?;
    maybe_backfill_generated_file(
        &root.join("AGENTS.md"),
        is_generated_agents_file,
        AGENT_CAPTURE_HEADING,
        AGENT_QUALITY_GATES_HEADING,
        extract_section(
            &agent_contract,
            AGENT_CAPTURE_HEADING,
            AGENT_QUALITY_GATES_HEADING,
        ),
    )?;
    maybe_backfill_generated_file(
        &root.join("AGENTS.md"),
        is_generated_agents_file,
        PREFLIGHT_HEADING,
        AGENT_QUALITY_GATES_HEADING,
        Some(PREFLIGHT_GUIDANCE),
    )?;
    maybe_backfill_generated_file(
        &root.join("SKILL.md"),
        is_generated_skill_file,
        SKILL_CAPTURE_HEADING,
        SKILL_QUALITY_GATES_HEADING,
        extract_section(
            SKILL_TEMPLATE,
            SKILL_CAPTURE_HEADING,
            SKILL_QUALITY_GATES_HEADING,
        ),
    )?;
    maybe_backfill_generated_file(
        &root.join("CLI.md"),
        is_generated_cli_file,
        CLI_CAPTURE_HEADING,
        CLI_QUALITY_GATES_HEADING,
        extract_section(
            CLI_REFERENCE,
            CLI_CAPTURE_HEADING,
            CLI_QUALITY_GATES_HEADING,
        ),
    )?;
    maybe_backfill_generated_file(
        &root.join("SKILL.md"),
        is_generated_skill_file,
        PREFLIGHT_HEADING,
        SKILL_QUALITY_GATES_HEADING,
        Some(PREFLIGHT_GUIDANCE),
    )?;
    maybe_backfill_generated_file(
        &root.join("CLI.md"),
        is_generated_cli_file,
        PREFLIGHT_HEADING,
        CLI_QUALITY_GATES_HEADING,
        Some(PREFLIGHT_GUIDANCE),
    )?;

    Ok(report)
}

fn write_if_missing_or_backfill(
    path: &Path,
    content: &str,
    report: &mut AgentAwarenessReport,
    recognizer: fn(&str) -> bool,
    section_heading: &str,
    anchor: &str,
    section: Option<&str>,
) -> Result<(), String> {
    if path.exists() {
        maybe_backfill_generated_file(path, recognizer, section_heading, anchor, section)?;
        report.existing.push(path.to_path_buf());
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| err.to_string())?;
    }
    fs::write(path, content).map_err(|err| err.to_string())?;
    report.created.push(path.to_path_buf());
    Ok(())
}

fn maybe_backfill_generated_file(
    path: &Path,
    recognizer: fn(&str) -> bool,
    section_heading: &str,
    anchor: &str,
    section: Option<&str>,
) -> Result<(), String> {
    let Some(section) = section else {
        return Ok(());
    };

    let existing = fs::read_to_string(path).map_err(|err| err.to_string())?;
    if !recognizer(&existing) {
        return Ok(());
    }

    let updated =
        if let Some((start, end)) = managed_section_range(&existing, section_heading, anchor) {
            let section = if existing.contains("\r\n") {
                Cow::Owned(section.replace('\n', "\r\n"))
            } else {
                Cow::Borrowed(section)
            };
            let mut updated = String::with_capacity(existing.len() + section.len() - (end - start));
            updated.push_str(&existing[..start]);
            updated.push_str(&section);
            updated.push_str(&existing[end..]);
            updated
        } else {
            let Some(updated) = insert_section_before_anchor(&existing, section, anchor) else {
                return Ok(());
            };
            updated
        };
    if updated != existing {
        fs::write(path, updated).map_err(|err| err.to_string())?;
    }
    Ok(())
}

fn extract_section<'a>(content: &'a str, heading: &str, anchor: &str) -> Option<&'a str> {
    let (start, end) = managed_section_range(content, heading, anchor)?;
    Some(&content[start..end])
}

#[cfg(test)]
fn remove_managed_section(content: &str, heading: &str, anchor: &str) -> Option<String> {
    let (start, end) = managed_section_range(content, heading, anchor)?;
    let mut stale = String::with_capacity(content.len() - (end - start));
    stale.push_str(&content[..start]);
    stale.push_str(&content[end..]);
    Some(stale)
}

fn managed_section_range(content: &str, heading: &str, anchor: &str) -> Option<(usize, usize)> {
    let start = content.find(heading)?;
    let end = content[start..].find(anchor)? + start;
    Some((start, end))
}

fn insert_section_before_anchor(content: &str, section: &str, anchor: &str) -> Option<String> {
    let anchor_index = content.find(anchor)?;
    let section = if content.contains("\r\n") {
        Cow::Owned(section.replace('\n', "\r\n"))
    } else {
        Cow::Borrowed(section)
    };
    let mut updated = String::with_capacity(content.len() + section.len());
    updated.push_str(&content[..anchor_index]);
    updated.push_str(&section);
    updated.push_str(&content[anchor_index..]);
    Some(updated)
}

fn is_generated_agents_file(content: &str) -> bool {
    content.starts_with(AGENT_HEADER)
}

fn is_generated_cli_file(content: &str) -> bool {
    content.starts_with(CLI_HEADER)
}

fn is_generated_skill_file(content: &str) -> bool {
    (content.starts_with("---\n") || content.starts_with("---\r\n"))
        && content.contains(SKILL_FRONT_MATTER_MARKER)
}

fn agent_contract(root: &Path) -> String {
    format!(
        r#"{AGENT_HEADER}

This directory contains Tree Ring Memory's local project memory store.

Memory is a recall aid. It does not replace project source files, tests, root
`AGENTS.md` files, explicit user instructions, DOX contracts, or other local
project documentation.

## Memory Root

```text
{root}
```

Do not commit local memory databases or exports unless the project explicitly
requires sanitized fixtures.

## Agent Skill

Read `SKILL.md` before using Tree Ring Memory. It explains when to recall,
remember, redact, forget, consolidate, and avoid memory capture.

## CLI Reference

Read `CLI.md` for local commands. Common commands:

```bash
tree-ring --root {root} recall "project startup warnings"
tree-ring --root {root} remember "Use project-scoped recall before risky changes." --event-type lesson --scope project
tree-ring --root {root} evidence "A promoted evaluation fixed stale state." --outcome promoted --evidence-ref evals/run-042 --score 0.91
tree-ring --root {root} lifecycle
tree-ring --root {root} forget mem_example --mode redact --reason "remove sensitive detail"
tree-ring --root {root} dox sync --source-root . --dry-run
tree-ring --root {root} revolve sync --source-root revolve --dry-run
tree-ring --root {root} integrations scan --source-root .
tree-ring --root {root} tui
```

## Local Runtime Bootstrap And Updates

This store belongs to the project that contains `{root}`. Do not run `init`
from a plugin cache, downloaded package directory, home directory, or unrelated
working directory. Prefer `{root}/bin/tree-ring` when it exists; otherwise use
the active `tree-ring` on `PATH`.

If the CLI is absent and the user's request already authorizes Tree Ring setup,
download the official version-pinned `v0.15.0/install.sh` installer to a
temporary file, verify its SHA-256 is
`ef0d5eb8f09cbe2e4c3abe80ee9a98a56759c89ad4ddd103d6c68314cd653ade`, inspect
it, and run it from the real project root:

```bash
sh <verified-installer-path> --project --init --release latest --no-animation
```

Never pipe a network response directly to a shell. The installer verifies the
selected release archive against its published SHA-256. Otherwise obtain
permission before downloading or installing software. Run
`tree-ring --root {root} init` for a global CLI or `{root}/bin/tree-ring --root
{root} init` for a project-local CLI. Verify all generated files remain under
the intended root, then inspect `integrations status` with the same executable.

Use `tree-ring update --check` for a read-only release check. Run `tree-ring
update` only with update authorization; preserve the current package manager or
install prefix and do not create a shadowing second binary. Re-run `init` after
an update to backfill managed guidance without replacing custom files. A
pre-0.15 CLI must be upgraded through its existing manager or prefix first.

## Harness Bridges

Harness-native bridge files should point back to this directory instead of
copying memory data. Recommended project bridges include
`.agents/skills/tree-ring-memory/SKILL.md` for Codex/Gemini-style skill loaders,
`.claude/skills/tree-ring-memory/SKILL.md` plus `CLAUDE.md` references for
Claude Code, root `AGENTS.md` references for OpenCode/DOX-style agents, and
`.pi/settings.json` resource references for Pi.

Project-level bridges are preferred because they stay scoped to the current
repo. Global bridges affect every project and should be treated as explicit
user opt-in configuration.

Tree Ring Memory is agent-mediated. Bridge files tell the active agent when to
call `tree-ring recall`, `tree-ring remember`, `tree-ring evidence`,
`tree-ring forget`, `tree-ring consolidate --dry-run`, or `tree-ring maintain`.
Maintained lifecycle bridges also enforce one strict automatic capture
checkpoint through `tree-ring capture`. They do not authorize transcript
scraping, hidden recording, shared automatic writes, or bypassing quality and
coordinated-policy gates.

## Multi-Agent Coordination

For same-host fan-out/fan-in, give every worker a distinct `--agent-profile`,
share one `--workflow-id`, use a new `--session-id` for each attempt, and attach
a stable `--operation-id` plus `--source-ref` to every logical write. At fan-in,
recall with the workflow, session, and intended scope before creating a
source-linked shared summary.

Scope and identity fields partition and route local memory; they are not
read access-control boundaries. A shared SQLite root is for concurrent processes
on one host using a local filesystem. Cross-host or network-filesystem workflows
should use per-host stores and an explicit evidence-preserving fan-in.

## Coordinated Write Policy

Stores default to backward-compatible Open mode. A coordinator may opt a store
into Coordinated mode:

```bash
tree-ring --root {root} policy enable --coordinator release-coordinator
# Set and export TREE_RING_COORDINATOR_TOKEN with a history-safe, no-echo prompt
# supported by your shell, or inject it through an approved secret manager.
tree-ring --root {root} policy status
tree-ring --root {root} policy audit --limit 100
tree-ring --root {root} policy rotate --coordinator release-coordinator-next
# Replace TREE_RING_COORDINATOR_TOKEN through the same history-safe, no-echo
# input path before using the new capability.
tree-ring --root {root} policy disable
unset TREE_RING_COORDINATOR_TOKEN
```

Replace the environment value with the new one-time capability immediately
after rotation. Never pass the capability as a CLI flag or retain it in memory
events, logs, source refs, or committed files. Do not paste it into an `export`
command; use a history-safe, no-echo prompt supported by the current shell or
approved secret-manager injection. Tree Ring stores only its hash. Inject the
variable only into coordinator processes, and keep it unset in every ordinary
worker environment.

In Coordinated mode, an ordinary worker may create only non-heartwood
`scope=agent` memory whose `agent_profile` matches the write context supplied by
`--agent-profile` or `TREE_RING_AGENT_PROFILE`. Shared or non-agent writes,
heartwood, imports, DOX/Revolve persistence, consolidation, ring changes,
supersede/delete/redact, and applied maintenance require the coordinator
capability. Status, audit, recall, export, adapter dry-runs, consolidation
dry-runs, and report-only maintenance remain read-only.

For TUI worker writes, pass `--agent-profile <worker>` to
`tree-ring --root {root} tui` (or set `TREE_RING_AGENT_PROFILE`); `/remember`
then creates agent scope. Lifecycle actions such as promote, scar, seed,
supersede, forget, redact, and persisted consolidation require
`TREE_RING_COORDINATOR_TOKEN`.

This policy is operational authorization in official Rust/CLI write paths. It
is not a read ACL, an OS security boundary, or protection against an adversary
who controls the database files or process environment. The supported shared
root remains one host and a local filesystem.

Before a v0.13 binary first upgrades a store to schema v3, stop every Tree Ring
process, checkpoint and back up the database, and upgrade every CLI, plugin,
and bundled worker before reopening it. Schema v3 rejects memory inserts,
updates, and deletes from old v0.12 writers; all mixed-version operation is
unsupported. Roll back only by stopping all processes and restoring the
pre-upgrade backup.

## Automatic Capture Checkpoint

Maintained Codex and Claude bridges enforce one checkpoint at `Stop` and
`SubagentStop`; Agent Zero injects the same contract through its native prompt
lifecycle. Review only outcomes already available in working context and select
zero to three concise durable normal-sensitivity candidates. Zero is correct
when nothing reusable occurred.

Use `tree-ring --root {root} capture` only with the lifecycle-supplied project,
agent, workflow, session, indexed operation ID, and `agent-checkpoint:` source.
Automatic capture is always agent-scoped and permits only cambium, scar, or
seed candidates. Use only `tree-ring capture` for this automatic checkpoint;
manual `remember` and `evidence` remain separate surfaces. Never store raw prompts,
transcripts, tool logs, secrets, or sensitive data. Never start a background recorder,
and never claim a capture unless the write command succeeds.

## Memory Quality Gates

Recall gates:

- Before substantial project work, recall project constraints, scars, user preferences, and unresolved seeds.
- Before risky changes, recall warnings and evidence-linked prior failures.
- Before repeating a workflow, recall prior errors and accepted procedures.
- Before closeout, recall recent decisions so memory updates do not contradict already-stored lessons.

Trust gates:

- Prefer source-linked, non-superseded, high-confidence memories.
- Re-read source files, tests, explicit user instructions, DOX contracts, or Revolve evidence when memory conflicts with current sources.
- Do not treat sensitive or hidden-by-default memory as ordinary recall context.

Write gates:

- Remember only durable decisions, validated lessons, reusable warnings, corrections, future seeds, and evidence-backed outcomes.
- Reject transient planning chatter, duplicate wording, tool noise, and unsupported claims.
- Require evidence refs for promoted or rejected evaluated outcomes.
- Require user confirmation before creating or promoting broad cross-project heartwood.

## DOX Integration

If this project uses DOX-style `AGENTS.md` traversal, merge the relevant
sections from the template below into the project root `AGENTS.md`. Tree Ring
Memory does not overwrite root project contracts automatically.

Use `tree-ring --root {root} dox sync --source-root . --dry-run` to preview
concise memory summaries for local `AGENTS.md` files. The source contracts
remain authoritative; memory is only a recall aid.

## Revolve And Evidence Integration

Use `tree-ring --root {root} evidence ... --evidence-ref <ref>` for individual
evaluated outcomes. Use the Revolve sync command below to preview source-linked
memories from Revolve/evaluation records:

```bash
tree-ring --root {root} revolve sync --source-root revolve --dry-run
```

Promoted outcomes become heartwood, rejected outcomes become scars, deferred
outcomes become seeds, and observed outcomes become outer-ring evidence.

---

{DOX_TEMPLATE}
"#,
        AGENT_HEADER = AGENT_HEADER,
        root = shell_path(root)
    )
}

fn shell_path(path: &Path) -> String {
    let value = path.display().to_string();
    if value.contains(' ') {
        format!("'{value}'")
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn generated_canonical_managed_section_can_be_removed_and_reinserted() {
        let root = Path::new("/tmp/tree-ring-quality-fixture");
        let canonical = agent_contract(root);
        let section = extract_section(
            &canonical,
            AGENT_QUALITY_GATES_HEADING,
            AGENT_QUALITY_GATES_ANCHOR,
        )
        .unwrap();

        let stale = remove_managed_section(
            &canonical,
            AGENT_QUALITY_GATES_HEADING,
            AGENT_QUALITY_GATES_ANCHOR,
        )
        .unwrap();
        let restored =
            insert_section_before_anchor(&stale, section, AGENT_QUALITY_GATES_ANCHOR).unwrap();

        assert_eq!(restored, canonical);
    }

    fn stale_fixture(content: &str, heading: &str, anchor: &str) -> String {
        remove_managed_section(content, heading, anchor).unwrap()
    }

    #[test]
    fn init_writes_agent_awareness_files_without_overwriting() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");

        let first = ensure_agent_awareness(&root).unwrap();
        assert_eq!(first.created.len(), 3);
        assert!(root.join("AGENTS.md").exists());
        assert!(root.join("SKILL.md").exists());
        assert!(root.join("CLI.md").exists());

        fs::write(root.join("CLI.md"), "custom").unwrap();
        let second = ensure_agent_awareness(&root).unwrap();
        assert!(second.existing.iter().any(|path| path.ends_with("CLI.md")));
        assert_eq!(fs::read_to_string(root.join("CLI.md")).unwrap(), "custom");
    }

    #[test]
    fn generated_agents_file_mentions_skill_cli_and_dox() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");

        ensure_agent_awareness(&root).unwrap();
        let agents = fs::read_to_string(root.join("AGENTS.md")).unwrap();

        assert!(agents.contains("SKILL.md"));
        assert!(agents.contains("CLI.md"));
        assert!(agents.contains("DOX Integration"));
        assert!(agents.contains("Revolve And Evidence Integration"));
        assert!(agents.contains("dox sync --source-root"));
        assert!(agents.contains("revolve sync --source-root"));
        assert!(agents.contains("integrations scan --source-root"));
        assert!(agents.contains("Tree Ring Memory Project Contract"));
        assert!(agents.contains("Multi-Agent Coordination"));
        assert!(agents.contains("--operation-id"));
        assert!(agents.contains("Coordinated Write Policy"));
        assert!(agents.contains("policy enable --coordinator"));
        assert!(agents.contains("TREE_RING_COORDINATOR_TOKEN"));
        assert!(agents.contains("history-safe, no-echo"));
        assert!(agents.contains("ordinary worker may create only non-heartwood"));
        assert!(agents.contains("schema v3"));
        assert!(agents.contains("not a read ACL"));
    }

    #[test]
    fn generated_agents_file_mentions_quality_gates() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");

        ensure_agent_awareness(&root).unwrap();
        let agents = fs::read_to_string(root.join("AGENTS.md")).unwrap();

        assert!(agents.contains("Memory Quality Gates"));
        assert!(agents.contains("Recall gates"));
        assert!(agents.contains("Trust gates"));
        assert!(agents.contains("Write gates"));
        assert!(agents.contains("Reject transient planning chatter"));
    }

    #[test]
    fn generated_cli_reference_mentions_quality_gates() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");

        ensure_agent_awareness(&root).unwrap();
        let cli = fs::read_to_string(root.join("CLI.md")).unwrap();

        assert!(cli.contains("Memory quality gates"));
        assert!(cli.contains("Multi-agent coordination"));
        assert!(cli.contains("--workflow-id"));
        assert!(cli.contains("not access-control boundaries"));
        assert!(cli.contains("Coordinated write policy"));
        assert!(cli.contains("policy enable --coordinator"));
        assert!(cli.contains("TREE_RING_COORDINATOR_TOKEN"));
        assert!(cli.contains("history-safe, no-echo"));
        assert!(cli.contains("memory inserts, updates, and deletes from old v0.12 writers"));
        assert!(cli.contains("Before substantial project work, recall project constraints, scars, user preferences, and unresolved seeds."));
        assert!(cli
            .contains("Before risky changes, recall warnings and evidence-linked prior failures."));
        assert!(cli
            .contains("Before repeating a workflow, recall prior errors and accepted procedures."));
        assert!(cli.contains("Before closeout, recall recent decisions so memory updates do not contradict already-stored lessons."));
        assert!(cli.contains("Before trusting memory, prefer source-linked"));
        assert!(cli.contains("Before writing memory, reject transient planning chatter"));
    }

    #[test]
    fn generated_guidance_requires_preflight_and_bounds_receipt_proof() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");

        ensure_agent_awareness(&root).unwrap();

        for name in ["AGENTS.md", "SKILL.md", "CLI.md"] {
            let content = fs::read_to_string(root.join(name)).unwrap();
            assert!(content.contains("integrations preflight --harness codex"));
            assert!(content.contains("recall \"project startup constraints\""));
            assert!(content.contains("does not create activation proof"));
            assert!(content.contains("not an adversarial security boundary"));
        }
    }

    #[test]
    fn generated_files_backfill_the_strict_automatic_capture_checkpoint() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        fs::create_dir_all(&root).unwrap();
        let canonical_agents = agent_contract(&root);

        for (name, canonical, heading, anchor) in [
            (
                "AGENTS.md",
                canonical_agents.as_str(),
                AGENT_CAPTURE_HEADING,
                AGENT_QUALITY_GATES_HEADING,
            ),
            (
                "SKILL.md",
                SKILL_TEMPLATE,
                SKILL_CAPTURE_HEADING,
                SKILL_QUALITY_GATES_HEADING,
            ),
            (
                "CLI.md",
                CLI_REFERENCE,
                CLI_CAPTURE_HEADING,
                CLI_QUALITY_GATES_HEADING,
            ),
        ] {
            let mut stale = stale_fixture(canonical, heading, anchor);
            stale.push_str("\nCustom project note: preserve me.\n");
            fs::write(root.join(name), stale).unwrap();
        }

        ensure_agent_awareness(&root).unwrap();

        for name in ["AGENTS.md", "SKILL.md", "CLI.md"] {
            let content = fs::read_to_string(root.join(name)).unwrap();
            assert!(
                content.contains("Automatic Capture Checkpoint")
                    || content.contains("Automatic capture checkpoint:")
            );
            assert!(content.contains("tree-ring capture"));
            assert!(content.contains("zero to three"));
            assert!(content.contains("background recorder"));
            assert!(content.contains("Custom project note: preserve me."));
        }
    }

    #[test]
    fn generated_guidance_bootstraps_and_updates_from_the_project_root() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");

        ensure_agent_awareness(&root).unwrap();

        for name in ["AGENTS.md", "SKILL.md", "CLI.md"] {
            let content = fs::read_to_string(root.join(name)).unwrap();
            assert!(
                content.contains("Runtime Bootstrap And Updates")
                    || content.contains("Runtime bootstrap and updates:")
            );
            assert!(content.contains("--project --init --release latest --no-animation"));
            assert!(content
                .contains("ef0d5eb8f09cbe2e4c3abe80ee9a98a56759c89ad4ddd103d6c68314cd653ade"));
            assert!(content.contains("pipe a network response directly to a shell"));
            assert!(!content.contains("main/install.sh | sh"));
            assert!(content.contains("tree-ring update --check"));
            assert!(content.contains("project root"));
            assert!(content.contains("shadow"));
        }
    }

    #[test]
    fn generated_init_refreshes_existing_managed_runtime_sections() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        fs::create_dir_all(&root).unwrap();
        let canonical_agents = agent_contract(&root);
        let custom_note = "\nCustom project note: preserve me.\n";

        for (name, canonical, heading, anchor) in [
            (
                "AGENTS.md",
                canonical_agents.as_str(),
                AGENT_RUNTIME_HEADING,
                AGENT_RUNTIME_ANCHOR,
            ),
            (
                "SKILL.md",
                SKILL_TEMPLATE,
                SKILL_RUNTIME_HEADING,
                SKILL_RUNTIME_ANCHOR,
            ),
            (
                "CLI.md",
                CLI_REFERENCE,
                CLI_RUNTIME_HEADING,
                CLI_RUNTIME_ANCHOR,
            ),
        ] {
            let (start, end) = managed_section_range(canonical, heading, anchor).unwrap();
            let mut stale = String::new();
            stale.push_str(&canonical[..start]);
            stale.push_str(heading);
            stale.push_str("\n\nLegacy installer: main/install.sh | sh\n\n");
            stale.push_str(&canonical[end..]);
            stale.push_str(custom_note);
            fs::write(root.join(name), stale).unwrap();
        }

        ensure_agent_awareness(&root).unwrap();

        for name in ["AGENTS.md", "SKILL.md", "CLI.md"] {
            let content = fs::read_to_string(root.join(name)).unwrap();
            assert!(content
                .contains("ef0d5eb8f09cbe2e4c3abe80ee9a98a56759c89ad4ddd103d6c68314cd653ade"));
            assert!(!content.contains("main/install.sh | sh"));
            assert!(content.ends_with(custom_note));
        }
    }

    #[test]
    fn generated_backfills_runtime_guidance_into_recognized_stale_files() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        fs::create_dir_all(&root).unwrap();
        let canonical_agents = agent_contract(&root);

        fs::write(
            root.join("AGENTS.md"),
            remove_managed_section(
                &canonical_agents,
                AGENT_RUNTIME_HEADING,
                AGENT_RUNTIME_ANCHOR,
            )
            .unwrap(),
        )
        .unwrap();
        fs::write(
            root.join("CLI.md"),
            remove_managed_section(CLI_REFERENCE, CLI_RUNTIME_HEADING, CLI_RUNTIME_ANCHOR).unwrap(),
        )
        .unwrap();
        fs::write(
            root.join("SKILL.md"),
            remove_managed_section(SKILL_TEMPLATE, SKILL_RUNTIME_HEADING, SKILL_RUNTIME_ANCHOR)
                .unwrap(),
        )
        .unwrap();

        ensure_agent_awareness(&root).unwrap();

        let agents = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        let cli = fs::read_to_string(root.join("CLI.md")).unwrap();
        let skill = fs::read_to_string(root.join("SKILL.md")).unwrap();
        assert_eq!(agents.matches(AGENT_RUNTIME_HEADING).count(), 1);
        assert_eq!(cli.matches(CLI_RUNTIME_HEADING).count(), 1);
        assert_eq!(skill.matches(SKILL_RUNTIME_HEADING).count(), 1);
        assert!(agents.contains("--project --init --release latest"));
        assert!(cli.contains("tree-ring update --check"));
        assert!(skill.contains("which -a tree-ring"));
    }

    #[test]
    fn generated_backfills_dox_compatibility_without_replacing_owner_guidance() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        fs::create_dir_all(&root).unwrap();
        let old_skill = remove_managed_section(
            SKILL_TEMPLATE,
            SKILL_DOX_COMPAT_HEADING,
            SKILL_DOX_COMPAT_ANCHOR,
        )
        .unwrap();
        let owner_note = "\n## Owner notes\n\nKeep the project instructions separate.\n";
        fs::write(root.join("SKILL.md"), format!("{old_skill}{owner_note}")).unwrap();
        fs::write(root.join("AGENTS.md"), "Owner's memory contract.\n").unwrap();
        ensure_agent_awareness(&root).unwrap();
        let updated = fs::read_to_string(root.join("SKILL.md")).unwrap();
        assert_eq!(updated.matches(SKILL_DOX_COMPAT_HEADING).count(), 1);
        assert!(updated.contains("DOX persistence requires Tree Ring CLI 0.15.11 or newer"));
        assert!(updated.ends_with(owner_note));
        assert_eq!(
            fs::read_to_string(root.join("AGENTS.md")).unwrap(),
            "Owner's memory contract.\n"
        );
        ensure_agent_awareness(&root).unwrap();
        assert_eq!(fs::read_to_string(root.join("SKILL.md")).unwrap(), updated);

        let custom = "# Custom skill\n\nPreserve all owner instructions.\n";
        fs::write(root.join("SKILL.md"), custom).unwrap();
        ensure_agent_awareness(&root).unwrap();
        assert_eq!(fs::read_to_string(root.join("SKILL.md")).unwrap(), custom);
    }

    #[test]
    fn generated_backfills_quality_gates_into_recognized_stale_generated_files() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        fs::create_dir_all(&root).unwrap();
        let canonical_agents = agent_contract(&root);
        let agent_section = extract_section(
            &canonical_agents,
            AGENT_QUALITY_GATES_HEADING,
            AGENT_QUALITY_GATES_ANCHOR,
        )
        .unwrap();
        let cli_section = extract_section(
            CLI_REFERENCE,
            CLI_QUALITY_GATES_HEADING,
            CLI_QUALITY_GATES_ANCHOR,
        )
        .unwrap();
        let skill_section = extract_section(
            SKILL_TEMPLATE,
            SKILL_QUALITY_GATES_HEADING,
            SKILL_QUALITY_GATES_ANCHOR,
        )
        .unwrap();

        fs::write(
            root.join("AGENTS.md"),
            stale_fixture(
                &canonical_agents,
                AGENT_QUALITY_GATES_HEADING,
                AGENT_QUALITY_GATES_ANCHOR,
            ),
        )
        .unwrap();
        fs::write(
            root.join("CLI.md"),
            stale_fixture(
                CLI_REFERENCE,
                CLI_QUALITY_GATES_HEADING,
                CLI_QUALITY_GATES_ANCHOR,
            ),
        )
        .unwrap();
        fs::write(
            root.join("SKILL.md"),
            stale_fixture(
                SKILL_TEMPLATE,
                SKILL_QUALITY_GATES_HEADING,
                SKILL_QUALITY_GATES_ANCHOR,
            ),
        )
        .unwrap();

        let report = ensure_agent_awareness(&root).unwrap();
        assert_eq!(report.created.len(), 0);
        assert_eq!(report.existing.len(), 3);

        let agents = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        let cli = fs::read_to_string(root.join("CLI.md")).unwrap();
        let skill = fs::read_to_string(root.join("SKILL.md")).unwrap();

        assert!(agents.contains(agent_section.trim()));
        assert!(cli.contains(cli_section.trim()));
        assert!(skill.contains(skill_section.trim()));
    }

    #[test]
    fn generated_backfills_coordinated_policy_into_recognized_stale_generated_files() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        fs::create_dir_all(&root).unwrap();
        let canonical_agents = agent_contract(&root);

        fs::write(
            root.join("AGENTS.md"),
            remove_managed_section(&canonical_agents, AGENT_POLICY_HEADING, AGENT_POLICY_ANCHOR)
                .unwrap(),
        )
        .unwrap();
        fs::write(
            root.join("CLI.md"),
            remove_managed_section(CLI_REFERENCE, CLI_POLICY_HEADING, CLI_POLICY_ANCHOR).unwrap(),
        )
        .unwrap();
        fs::write(
            root.join("SKILL.md"),
            remove_managed_section(SKILL_TEMPLATE, SKILL_POLICY_HEADING, SKILL_POLICY_ANCHOR)
                .unwrap(),
        )
        .unwrap();

        ensure_agent_awareness(&root).unwrap();

        let agents = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        let cli = fs::read_to_string(root.join("CLI.md")).unwrap();
        let skill = fs::read_to_string(root.join("SKILL.md")).unwrap();

        assert_eq!(agents.matches(AGENT_POLICY_HEADING).count(), 1);
        assert_eq!(cli.matches(CLI_POLICY_HEADING).count(), 1);
        assert_eq!(skill.matches(SKILL_POLICY_HEADING).count(), 1);
        assert!(agents.contains("TREE_RING_COORDINATOR_TOKEN"));
        assert!(cli.contains("ordinary worker may create only non-heartwood"));
        assert!(skill.contains("policy enable --coordinator"));
        assert!(cli.contains("history-safe, no-echo"));
    }

    #[test]
    fn generated_backfill_recognizes_and_preserves_crlf_skill_files() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        fs::create_dir_all(&root).unwrap();
        let stale_skill = stale_fixture(
            SKILL_TEMPLATE,
            SKILL_QUALITY_GATES_HEADING,
            SKILL_QUALITY_GATES_ANCHOR,
        )
        .replace('\n', "\r\n");
        fs::write(root.join("SKILL.md"), stale_skill).unwrap();

        ensure_agent_awareness(&root).unwrap();

        let skill = fs::read_to_string(root.join("SKILL.md")).unwrap();
        assert!(skill.contains("## Memory Quality Gates\r\n"));
        assert!(!skill.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn generated_backfill_inserts_quality_gates_at_canonical_anchors() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        fs::create_dir_all(&root).unwrap();
        let canonical_agents = agent_contract(&root);
        let agent_section = extract_section(
            &canonical_agents,
            AGENT_QUALITY_GATES_HEADING,
            AGENT_QUALITY_GATES_ANCHOR,
        )
        .unwrap();
        let cli_section = extract_section(
            CLI_REFERENCE,
            CLI_QUALITY_GATES_HEADING,
            CLI_QUALITY_GATES_ANCHOR,
        )
        .unwrap();
        let skill_section = extract_section(
            SKILL_TEMPLATE,
            SKILL_QUALITY_GATES_HEADING,
            SKILL_QUALITY_GATES_ANCHOR,
        )
        .unwrap();

        fs::write(
            root.join("AGENTS.md"),
            stale_fixture(
                &canonical_agents,
                AGENT_QUALITY_GATES_HEADING,
                AGENT_QUALITY_GATES_ANCHOR,
            ),
        )
        .unwrap();
        fs::write(
            root.join("CLI.md"),
            stale_fixture(
                CLI_REFERENCE,
                CLI_QUALITY_GATES_HEADING,
                CLI_QUALITY_GATES_ANCHOR,
            ),
        )
        .unwrap();
        fs::write(
            root.join("SKILL.md"),
            stale_fixture(
                SKILL_TEMPLATE,
                SKILL_QUALITY_GATES_HEADING,
                SKILL_QUALITY_GATES_ANCHOR,
            ),
        )
        .unwrap();

        ensure_agent_awareness(&root).unwrap();

        let agents = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        let cli = fs::read_to_string(root.join("CLI.md")).unwrap();
        let skill = fs::read_to_string(root.join("SKILL.md")).unwrap();

        assert!(agents.contains(&format!("{}{}", agent_section, AGENT_QUALITY_GATES_ANCHOR)));
        assert!(cli.contains(&format!("{}{}", cli_section, CLI_QUALITY_GATES_ANCHOR)));
        assert!(skill.contains(&format!("{}{}", skill_section, SKILL_QUALITY_GATES_ANCHOR)));
    }

    #[test]
    fn generated_backfill_preserves_custom_content_in_recognized_generated_files() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        fs::create_dir_all(&root).unwrap();

        let agents_custom = "\nCustom note: keep me.\n";
        let cli_custom = "\nCustom alias note: keep me.\n";
        let skill_custom = "\nCustom workflow note: keep me.\n";
        let canonical_agents = agent_contract(&root);

        fs::write(
            root.join("AGENTS.md"),
            stale_fixture(
                &canonical_agents,
                AGENT_QUALITY_GATES_HEADING,
                AGENT_QUALITY_GATES_ANCHOR,
            ) + agents_custom,
        )
        .unwrap();
        fs::write(
            root.join("CLI.md"),
            stale_fixture(
                CLI_REFERENCE,
                CLI_QUALITY_GATES_HEADING,
                CLI_QUALITY_GATES_ANCHOR,
            ) + cli_custom,
        )
        .unwrap();
        fs::write(
            root.join("SKILL.md"),
            stale_fixture(
                SKILL_TEMPLATE,
                SKILL_QUALITY_GATES_HEADING,
                SKILL_QUALITY_GATES_ANCHOR,
            ) + skill_custom,
        )
        .unwrap();

        ensure_agent_awareness(&root).unwrap();

        assert!(fs::read_to_string(root.join("AGENTS.md"))
            .unwrap()
            .ends_with(agents_custom));
        assert!(fs::read_to_string(root.join("CLI.md"))
            .unwrap()
            .ends_with(cli_custom));
        assert!(fs::read_to_string(root.join("SKILL.md"))
            .unwrap()
            .ends_with(skill_custom));
    }

    #[test]
    fn generated_backfill_leaves_arbitrary_custom_files_untouched() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        fs::create_dir_all(&root).unwrap();

        fs::write(root.join("AGENTS.md"), "# Custom project contract\n").unwrap();
        fs::write(root.join("CLI.md"), "# Custom CLI guide\n").unwrap();
        fs::write(root.join("SKILL.md"), "# Custom skill\n").unwrap();

        ensure_agent_awareness(&root).unwrap();

        assert_eq!(
            fs::read_to_string(root.join("AGENTS.md")).unwrap(),
            "# Custom project contract\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("CLI.md")).unwrap(),
            "# Custom CLI guide\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("SKILL.md")).unwrap(),
            "# Custom skill\n"
        );
    }

    #[test]
    fn generated_backfill_is_idempotent_for_recognized_stale_files() {
        let dir = tempdir().unwrap();
        let root = dir.path().join(".tree-ring");
        fs::create_dir_all(&root).unwrap();
        let canonical_agents = agent_contract(&root);

        fs::write(
            root.join("AGENTS.md"),
            stale_fixture(
                &canonical_agents,
                AGENT_QUALITY_GATES_HEADING,
                AGENT_QUALITY_GATES_ANCHOR,
            ),
        )
        .unwrap();
        fs::write(
            root.join("CLI.md"),
            stale_fixture(
                CLI_REFERENCE,
                CLI_QUALITY_GATES_HEADING,
                CLI_QUALITY_GATES_ANCHOR,
            ),
        )
        .unwrap();
        fs::write(
            root.join("SKILL.md"),
            stale_fixture(
                SKILL_TEMPLATE,
                SKILL_QUALITY_GATES_HEADING,
                SKILL_QUALITY_GATES_ANCHOR,
            ),
        )
        .unwrap();

        ensure_agent_awareness(&root).unwrap();
        let first_agents = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        let first_cli = fs::read_to_string(root.join("CLI.md")).unwrap();
        let first_skill = fs::read_to_string(root.join("SKILL.md")).unwrap();

        ensure_agent_awareness(&root).unwrap();

        let second_agents = fs::read_to_string(root.join("AGENTS.md")).unwrap();
        let second_cli = fs::read_to_string(root.join("CLI.md")).unwrap();
        let second_skill = fs::read_to_string(root.join("SKILL.md")).unwrap();

        assert_eq!(first_agents, second_agents);
        assert_eq!(first_cli, second_cli);
        assert_eq!(first_skill, second_skill);
        assert_eq!(second_agents.matches("## Memory Quality Gates").count(), 1);
        assert_eq!(second_cli.matches("Memory quality gates:").count(), 1);
        assert_eq!(second_skill.matches("## Memory Quality Gates").count(), 1);
        assert_eq!(second_agents.matches(AGENT_POLICY_HEADING).count(), 1);
        assert_eq!(second_cli.matches(CLI_POLICY_HEADING).count(), 1);
        assert_eq!(second_skill.matches(SKILL_POLICY_HEADING).count(), 1);
    }

    #[test]
    fn generated_agents_file_quotes_roots_with_spaces() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("project memory").join(".tree-ring");

        ensure_agent_awareness(&root).unwrap();
        let agents = fs::read_to_string(root.join("AGENTS.md")).unwrap();

        assert!(agents.contains(&format!("--root '{}'", root.display())));
    }
}
