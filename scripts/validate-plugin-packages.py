#!/usr/bin/env python3
"""Validate the repo-scoped A0 Lite, Codex and Claude Code plugin packages."""

from __future__ import annotations

import ast
import copy
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any
from zipfile import ZipFile


ROOT = Path(__file__).resolve().parents[1]
PLUGIN = ROOT / "plugins" / "tree-ring-memory"
CODEX_SKILLS_ONLY = PLUGIN / "packaging" / "codex-skills-only"
CODEX_SKILLS_BUILDER = PLUGIN / "packaging" / "build-codex-skills-only.py"
LIFECYCLE_EVENTS = {"SessionStart", "SubagentStart", "Stop", "SubagentStop"}
UNSAFE_TOKEN_EXPORT = "export TREE_RING_COORDINATOR_TOKEN='<"
CANONICAL_ISSUES = "https://github.com/TerminallyLazy/Tree-Ring-Memory/issues"
CANONICAL_ADVISORY = "https://github.com/TerminallyLazy/Tree-Ring-Memory/security/advisories/new"


def load_json(path: Path) -> dict[str, Any]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise SystemExit(f"{path.relative_to(ROOT)} must contain a JSON object")
    return value


def require(condition: bool, message: str) -> None:
    if not condition:
        raise SystemExit(message)


def require_markers(path: Path, markers: list[str]) -> None:
    text = " ".join(path.read_text(encoding="utf-8").split())
    missing = [marker for marker in markers if " ".join(marker.split()) not in text]
    require(not missing, f"{path.relative_to(ROOT)} is missing: {', '.join(missing)}")


def validate_marketplace_source(source: str, expected: str) -> Path:
    require(source == expected, f"marketplace source must be {expected}")
    require(source.startswith("./") and ".." not in Path(source).parts, "unsafe marketplace source")
    resolved = (ROOT / source).resolve()
    require(resolved == PLUGIN.resolve(), "marketplace source does not resolve to the plugin")
    return resolved


def validate_codex() -> None:
    marketplace = load_json(ROOT / ".agents" / "plugins" / "marketplace.json")
    require(marketplace.get("name") == "tree-ring-memory", "Codex marketplace name is stale")
    require(
        marketplace.get("interface", {}).get("displayName") == "Tree Ring Memory",
        "Codex marketplace display name is stale",
    )
    entries = marketplace.get("plugins")
    require(isinstance(entries, list) and len(entries) == 1, "Codex marketplace must contain one plugin")
    entry = entries[0]
    require(entry.get("name") == "tree-ring-memory", "Codex marketplace plugin name is stale")
    source = entry.get("source")
    require(isinstance(source, dict) and source.get("source") == "local", "Codex source must be local")
    validate_marketplace_source(source.get("path", ""), "./plugins/tree-ring-memory")
    require(entry.get("policy") == {"installation": "AVAILABLE", "authentication": "ON_INSTALL"}, "Codex policy is incomplete")
    require(entry.get("category") == "Developer Tools", "Codex category is stale")

    manifest = load_json(PLUGIN / ".codex-plugin" / "plugin.json")
    require(manifest.get("name") == "tree-ring-memory", "Codex manifest name is stale")
    require(manifest.get("version") == "0.3.10", "Codex manifest version is stale")
    require(manifest.get("skills") == "./skills/", "Codex skills path is stale")
    require(manifest.get("hooks") == "./hooks/codex-hooks.json", "Codex lifecycle hook path is stale")
    for unsupported in ("mcpServers", "apps"):
        require(unsupported not in manifest, f"repository Codex plugin must not declare {unsupported}")
    interface = manifest.get("interface")
    require(isinstance(interface, dict), "Codex interface metadata is required")
    require("screenshots" not in interface, "skills-only Codex ZIP must not declare screenshots")
    for asset_key in ("composerIcon", "logo"):
        asset = interface.get(asset_key)
        require(isinstance(asset, str) and asset.startswith("./assets/"), f"Codex {asset_key} path is invalid")
        require((PLUGIN / asset).is_file(), f"Codex {asset_key} asset is missing")

    validate_hook_config(
        PLUGIN / "hooks" / "codex-hooks.json",
        command='"${PLUGIN_ROOT}/hooks/codex-hook.sh"',
        expect_exec_form=False,
    )
    validate_hook_script(PLUGIN / "hooks" / "codex-hook.sh", "codex")


def validate_claude() -> None:
    marketplace = load_json(ROOT / ".claude-plugin" / "marketplace.json")
    require(marketplace.get("name") == "tree-ring-memory", "Claude marketplace name is stale")
    require(marketplace.get("version") == "0.3.7", "Claude marketplace version is stale")
    require(isinstance(marketplace.get("owner"), dict), "Claude marketplace owner is required")
    entries = marketplace.get("plugins")
    require(isinstance(entries, list) and len(entries) == 1, "Claude marketplace must contain one plugin")
    entry = entries[0]
    require(entry.get("name") == "tree-ring-memory", "Claude marketplace plugin name is stale")
    validate_marketplace_source(entry.get("source", ""), "./plugins/tree-ring-memory")
    require("version" not in entry, "Claude marketplace entry must defer to plugin.json version")

    manifest = load_json(PLUGIN / ".claude-plugin" / "plugin.json")
    require(manifest.get("name") == "tree-ring-memory", "Claude manifest name is stale")
    require(manifest.get("version") == marketplace.get("version"), "Claude versions are not synchronized")
    require(manifest.get("skills") == "./skills/", "Claude skills path is stale")
    require(manifest.get("hooks") == "./hooks/claude-hooks.json", "Claude lifecycle hook path is stale")

    expected_commands = {
        "tree-ring-audit.md",
        "tree-ring-capture.md",
        "tree-ring-certify.md",
        "tree-ring-dox-sync.md",
        "tree-ring-recall.md",
        "tree-ring-status.md",
        "tree-ring-update.md",
    }
    actual_commands = {path.name for path in (PLUGIN / "commands").glob("*.md")}
    require(actual_commands == expected_commands, "Claude command package is incomplete")

    validate_hook_config(
        PLUGIN / "hooks" / "claude-hooks.json",
        command="${CLAUDE_PLUGIN_ROOT}/hooks/claude-hook.sh",
        expect_exec_form=True,
    )
    validate_hook_script(PLUGIN / "hooks" / "claude-hook.sh", "claude-code")


def validate_hook_config(path: Path, *, command: str, expect_exec_form: bool) -> None:
    config = load_json(path)
    events = config.get("hooks")
    require(isinstance(events, dict), f"{path.relative_to(ROOT)} hooks object is required")
    require(set(events) == LIFECYCLE_EVENTS, f"{path.relative_to(ROOT)} must register the exact lifecycle contract")

    for event in sorted(LIFECYCLE_EVENTS):
        groups = events[event]
        require(isinstance(groups, list) and len(groups) == 1, f"{path.relative_to(ROOT)} {event} group is invalid")
        require("matcher" not in groups[0], f"{path.relative_to(ROOT)} {event} must handle every start source")
        handlers = groups[0].get("hooks")
        require(isinstance(handlers, list) and len(handlers) == 1, f"{path.relative_to(ROOT)} {event} handler is invalid")
        handler = handlers[0]
        require(handler.get("type") == "command", f"{path.relative_to(ROOT)} {event} must use a command hook")
        require(handler.get("command") == command, f"{path.relative_to(ROOT)} {event} command is stale")
        require(handler.get("timeout") == 10, f"{path.relative_to(ROOT)} {event} timeout must remain bounded")
        require(handler.get("async") in (None, False), f"{path.relative_to(ROOT)} {event} must not run in the background")
        if expect_exec_form:
            require(handler.get("args") == [], f"{path.relative_to(ROOT)} {event} must use safe exec form")
        else:
            require("args" not in handler, f"{path.relative_to(ROOT)} {event} uses unsupported Codex args")
            require(
                handler.get("additionalContextLimit") == (6000 if event in {"SessionStart", "SubagentStart"} else None),
                f"{path.relative_to(ROOT)} {event} context limit is stale",
            )


def validate_hook_script(path: Path, harness: str) -> None:
    text = path.read_text(encoding="utf-8")
    require(os.access(path, os.X_OK), f"{path.relative_to(ROOT)} must be executable")
    require(".tree-ring/bin/tree-ring" in text, f"{path.relative_to(ROOT)} must prefer the project-local CLI")
    require("git rev-parse --show-toplevel" in text, f"{path.relative_to(ROOT)} must resolve the project root")
    require(
        "[ ! -e .tree-ring ] && [ ! -L .tree-ring ]" in text,
        f"{path.relative_to(ROOT)} must skip only genuinely absent memory roots",
    )
    managed_hook = ".codex/hooks.json" if harness == "codex" else ".claude/settings.json"
    require(managed_hook in text, f"{path.relative_to(ROOT)} must detect the project-managed hook")
    for version in (2, 3, 4):
        require(
            f'Tree Ring Memory managed lifecycle v{version}"' in text,
            f"{path.relative_to(ROOT)} must recognize managed lifecycle v{version}",
        )
    require(
        text.index(managed_hook) < text.index('exec "$tree_ring"'),
        f"{path.relative_to(ROOT)} must enforce ownership before invoking the CLI",
    )
    require(
        f'--root .tree-ring integrations hook --harness {harness} --input-json-stdin' in text,
        f"{path.relative_to(ROOT)} does not invoke the {harness} lifecycle entry point",
    )
    require("PLUGIN_DATA" not in text, f"{path.relative_to(ROOT)} must not persist lifecycle input")
    require("CLAUDE_PLUGIN_DATA" not in text, f"{path.relative_to(ROOT)} must not persist lifecycle input")
    require(">>" not in text and "tee " not in text, f"{path.relative_to(ROOT)} must not append lifecycle input")

    events = {
        "SessionStart": b'{"hook_event_name":"SessionStart","session_id":"validation-session"}\n',
        "SubagentStart": b'{"hook_event_name":"SubagentStart","session_id":"validation-session","agent_id":"worker-1","agent_type":"worker"}\n',
        "Stop": b'{"hook_event_name":"Stop","session_id":"validation-session","stop_hook_active":false,"transcript_path":"/private/transcript.jsonl","last_assistant_message":"must remain opaque"}\n',
        "SubagentStop": b'{"hook_event_name":"SubagentStop","session_id":"validation-session","agent_id":"worker-1","agent_type":"worker","transcript_path":"/private/worker.jsonl","last_assistant_message":"must remain opaque"}\n',
    }
    with tempfile.TemporaryDirectory() as temporary:
        project = Path(temporary)
        cli = project / ".tree-ring" / "bin" / "tree-ring"
        cli.parent.mkdir(parents=True)
        cli.write_text(
            "#!/bin/sh\n"
            "printf '%s\\n' \"$@\" > \"$TREE_RING_TEST_ARGS\"\n"
            "cat > \"$TREE_RING_TEST_STDIN\"\n"
            "printf '%s\\n' '{\"hookSpecificOutput\":{\"additionalContext\":\"validated\"}}'\n",
            encoding="utf-8",
        )
        cli.chmod(0o755)
        args_capture = project / "args"
        stdin_capture = project / "stdin"
        environment = os.environ.copy()
        environment["TREE_RING_TEST_ARGS"] = str(args_capture)
        environment["TREE_RING_TEST_STDIN"] = str(stdin_capture)
        for event_name in sorted(LIFECYCLE_EVENTS):
            event = events[event_name]
            result = subprocess.run(
                [str(path)],
                cwd=project,
                env=environment,
                input=event,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=True,
            )
            require(stdin_capture.read_bytes() == event, f"{path.relative_to(ROOT)} changed {event_name} JSON on stdin")
            require(
                args_capture.read_text(encoding="utf-8").splitlines()
                == ["--root", ".tree-ring", "integrations", "hook", "--harness", harness, "--input-json-stdin"],
                f"{path.relative_to(ROOT)} passed unexpected lifecycle arguments",
            )
            require(b"validated" in result.stdout, f"{path.relative_to(ROOT)} did not forward CLI output")
            args_capture.unlink()
            stdin_capture.unlink()

        managed_path = project / managed_hook
        managed_path.parent.mkdir(parents=True, exist_ok=True)
        for version in (2, 3, 4):
            managed_path.write_text(
                f'{{"description":"Tree Ring Memory managed lifecycle v{version}"}}\n',
                encoding="utf-8",
            )
            duplicate = subprocess.run(
                [str(path)],
                cwd=project,
                env=environment,
                input=events["Stop"],
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                check=True,
            )
            require(duplicate.stdout == b"", f"{path.relative_to(ROOT)} emitted duplicate v{version} context")
            require(not args_capture.exists(), f"{path.relative_to(ROOT)} invoked the CLI for managed v{version}")
            require(not stdin_capture.exists(), f"{path.relative_to(ROOT)} persisted managed v{version} input")

        managed_path.write_text(
            '{"description":"Tree Ring Memory managed lifecycle v5"}\n',
            encoding="utf-8",
        )
        unsupported = subprocess.run(
            [str(path)],
            cwd=project,
            env=environment,
            input=events["SessionStart"],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=True,
        )
        require(args_capture.exists(), f"{path.relative_to(ROOT)} incorrectly accepted managed lifecycle v5")
        require(stdin_capture.read_bytes() == events["SessionStart"], f"{path.relative_to(ROOT)} dropped v5 fallback input")
        require(b"validated" in unsupported.stdout, f"{path.relative_to(ROOT)} did not run the v5 fallback")

    validate_hook_store_boundary(path)


def validate_hook_store_boundary(path: Path) -> None:
    """Uninitialized worktrees are quiet; existing roots retain CLI failures."""
    with tempfile.TemporaryDirectory(prefix="tree-ring-hook-boundary-") as temporary:
        # Git emits a physical worktree admin path. macOS often supplies an
        # aliased temporary directory, so start both checkouts at the same root.
        base = Path(temporary).resolve()
        primary = base / "primary checkout"
        worktree = base / "linked worktree"
        primary.mkdir()
        subprocess.run(["git", "init", "-q", str(primary)], check=True, capture_output=True)
        (primary / "fixture.txt").write_text("synthetic hook fixture\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(primary), "add", "fixture.txt"], check=True)
        subprocess.run(
            ["git", "-C", str(primary), "-c", "user.name=Tree Ring Test",
             "-c", "user.email=test@example.invalid", "commit", "-qm", "fixture"],
            check=True,
        )
        subprocess.run(
            ["git", "-C", str(primary), "worktree", "add", "--detach", str(worktree), "HEAD"],
            check=True, capture_output=True,
        )
        nested = worktree / "nested directory"
        nested.mkdir()
        unrelated = base / "uninitialized directory"
        unrelated.mkdir()
        sentinel = primary / ".tree-ring" / "sentinel"
        sentinel.parent.mkdir()
        sentinel.write_text("primary memory must remain untouched\n", encoding="utf-8")
        fake_bin = base / "bin"
        fake_bin.mkdir()
        invoked = base / "invoked"
        cli = fake_bin / "tree-ring"
        cli.write_text(
            "#!/bin/sh\n"
            'printf invoked > "$TREE_RING_TEST_INVOKED"\n'
            "printf 'existing-store-diagnostic\\n' >&2\n"
            "exit 42\n",
            encoding="utf-8",
        )
        cli.chmod(0o755)
        environment = os.environ.copy()
        environment["PATH"] = str(fake_bin) + os.pathsep + environment.get("PATH", "")
        environment["TREE_RING_TEST_INVOKED"] = str(invoked)

        def run_events(cwd: Path, *, absent: bool) -> None:
            for event in sorted(LIFECYCLE_EVENTS):
                result = subprocess.run(
                    [str(path)], cwd=cwd, env=environment,
                    input=json.dumps({"hook_event_name": event, "session_id": "fixture",
                                      "agent_id": "worker", "agent_type": "worker",
                                      "cwd": str(cwd), "stop_hook_active": False}),
                    text=True, capture_output=True,
                )
                if absent:
                    require(result.returncode == 0 and result.stdout == "" and result.stderr == "",
                            f"{path.relative_to(ROOT)} must quietly skip {event} without a local store")
                    require(not invoked.exists(), "absent-root hook must not invoke the CLI")
                else:
                    require(result.returncode == 42 and "existing-store-diagnostic" in result.stderr,
                            f"{path.relative_to(ROOT)} hid the existing-root {event} diagnostic")
                    require(invoked.exists(), "existing-root hook must reach the CLI")
                    invoked.unlink()

        run_events(nested, absent=True)
        run_events(unrelated, absent=True)
        memory_root = worktree / ".tree-ring"
        require(not memory_root.exists(), "hook must not initialize an absent worktree store")
        memory_root.mkdir()
        run_events(nested, absent=False)
        (memory_root / "activation.json").write_text("{invalid", encoding="utf-8")
        run_events(nested, absent=False)
        (memory_root / "activation.json").unlink()
        memory_root.rmdir()
        memory_root.write_text("not a directory", encoding="utf-8")
        run_events(nested, absent=False)
        memory_root.unlink()
        memory_root.symlink_to(worktree / "missing-target", target_is_directory=True)
        run_events(nested, absent=False)
        memory_root.unlink()
        target = worktree / "existing-target"
        target.mkdir()
        memory_root.symlink_to(target, target_is_directory=True)
        run_events(nested, absent=False)
        require(sentinel.read_text(encoding="utf-8") == "primary memory must remain untouched\n",
                "worktree hook must not alter primary-checkout memory")
        if path.name == "codex-hook.sh":
            validate_codex_worktree_hook_source(path, primary, worktree, nested, environment, invoked)


def validate_codex_worktree_hook_source(
    path: Path, primary: Path, worktree: Path, cwd: Path,
    environment: dict[str, str], invoked: Path,
) -> None:
    """Match Codex's root-layer source replacement, not an OR of both files."""
    marker = '{"description":"Tree Ring Memory managed lifecycle v4"}\n'
    local_dir = worktree / ".codex"
    local_dir.mkdir()
    local_hook = local_dir / "hooks.json"
    local_hook.write_text(marker, encoding="utf-8")
    primary_hook = primary / ".codex" / "hooks.json"

    def check(label: str, *, skip: bool) -> None:
        for event in sorted(LIFECYCLE_EVENTS):
            result = subprocess.run(
                [str(path)], cwd=cwd, env=environment,
                input=json.dumps({"hook_event_name": event, "session_id": "fixture",
                                  "agent_id": "worker", "agent_type": "worker",
                                  "cwd": str(cwd), "stop_hook_active": False}),
                text=True, capture_output=True,
            )
            if skip:
                require(result.returncode == 0 and not result.stdout and not result.stderr,
                        f"Codex {label}: effective managed hook should own {event}")
                require(not invoked.exists(), f"Codex {label}: duplicate CLI invocation")
            else:
                require(result.returncode == 42 and "existing-store-diagnostic" in result.stderr,
                        f"Codex {label}: ignored/uncertain hook must not suppress {event}")
                require(invoked.exists(), f"Codex {label}: CLI was not invoked")
                invoked.unlink()

    check("local-only managed hook is ignored", skip=False)
    primary_hook.parent.mkdir()
    primary_hook.write_text(marker, encoding="utf-8")
    local_hook.unlink()
    check("primary managed hook replaces local source", skip=True)
    local_dir.rmdir()
    check("absent worktree config directory creates no root layer", skip=False)
    local_dir.mkdir()
    local_hook.write_text(marker, encoding="utf-8")
    primary_hook.write_text('{"description":"unmanaged hook"}\n', encoding="utf-8")
    check("unmanaged primary does not fall back to managed local", skip=False)
    primary_hook.write_text(marker, encoding="utf-8")

    admin = Path(subprocess.check_output(
        ["git", "-C", str(worktree), "rev-parse", "--absolute-git-dir"], text=True,
    ).strip())
    backlink = admin / "gitdir"
    original_backlink = backlink.read_bytes()
    backlink.write_text(str(primary / ".git") + "\n", encoding="utf-8")
    check("mismatched reciprocal backlink", skip=False)
    backlink.write_bytes(original_backlink)
    saved_backlink = admin / "gitdir.fixture"
    backlink.rename(saved_backlink)
    backlink.symlink_to(saved_backlink)
    check("symlinked reciprocal metadata", skip=False)
    backlink.unlink()
    saved_backlink.rename(backlink)
    backlink.write_text("x" * 65537, encoding="utf-8")
    check("oversized reciprocal metadata", skip=False)
    backlink.write_bytes(original_backlink.rstrip(b"\n") + b"\x00\n")
    check("NUL metadata must not normalize into a valid pointer", skip=False)
    backlink.write_text(os.path.relpath(worktree / ".git", admin) + "\n", encoding="utf-8")
    (worktree / ".git").write_text(
        "gitdir: " + os.path.relpath(admin, worktree) + "\n", encoding="utf-8",
    )
    check("relative reciprocal metadata", skip=True)

    outside = primary.parent / "outside"
    outside.mkdir()
    alias = outside / "alias"
    alias.symlink_to(admin.parent, target_is_directory=True)
    local_hook.write_text('{"description":"local unmanaged hook"}\n', encoding="utf-8")
    (worktree / ".git").write_text(
        "gitdir: " + str(alias / admin.name) + "\n", encoding="utf-8",
    )
    check("partial directory alias cannot invent a primary source", skip=False)
    repository_alias = primary.parent / "primary-alias"
    repository_alias.symlink_to(primary, target_is_directory=True)
    (worktree / ".git").write_text(
        "gitdir: " + str(repository_alias / ".git" / "worktrees" / admin.name) + "\n",
        encoding="utf-8",
    )
    check("whole primary checkout alias proves ownership", skip=True)

    # A separate Git directory inside the primary checkout is valid only when
    # the primary .git pointer proves ownership of that exact common directory.
    old_common = primary / ".git"
    new_common = primary / ".git-data"
    relative_admin = admin.relative_to(old_common)
    old_common.rename(new_common)
    old_common.write_text("gitdir: .git-data\n", encoding="utf-8")
    (worktree / ".git").write_text(
        "gitdir: " + str(new_common / relative_admin) + "\n", encoding="utf-8",
    )
    check("owned separate Git directory", skip=True)
    other_common = primary.parent / "unowned-common"
    other_common.mkdir()
    old_common.write_text("gitdir: " + str(other_common) + "\n", encoding="utf-8")
    check("unproven primary ownership", skip=False)


def validate_public_skill(content: str) -> None:
    require(content.startswith("---\n") and "\n---\n" in content, "public skill requires front matter")
    header = content.split("\n---\n", 1)[0]
    keys = [line.split(":", 1)[0] for line in header.splitlines()[1:] if line and not line[0].isspace()]
    require(set(keys) == {"name", "description", "license"} and len(keys) == 3, "public skill must omit ignored metadata and interface front matter")


def validate_public_skill_interface(content: bytes) -> None:
    # JSON is a YAML subset; the profile uses it so checks can validate structure
    # and types without introducing a YAML dependency into package tooling.
    agent = json.loads(content)
    require(isinstance(agent, dict) and set(agent) == {"interface"}, "public skill agent file needs only interface")
    interface = agent["interface"]
    require(isinstance(interface, dict) and set(interface) == {"display_name", "short_description", "default_prompt"}, "public skill interface must use supported snake_case fields")
    for key, value in interface.items():
        require(isinstance(value, str) and bool(value.strip()), f"public skill interface {key} must be a nonempty string")
    require(25 <= len(interface["short_description"]) <= 64, "public skill description must fit Codex skill UI")
    require("$tree-ring-memory" in interface["default_prompt"], "skill prompt must name the skill")


def validate_public_skill_renderer() -> None:
    spec = importlib.util.spec_from_file_location("public_builder", CODEX_SKILLS_BUILDER)
    builder = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(builder)
    source = "---\nname: tree-ring-memory\nmetadata:\n  version: legacy\n  nested:\n    ignored: true\nlicense: MIT\ndescription: Example\n---\n# Body\nmetadata: keep this body text\n"
    rendered = builder.public_skill(source)
    require(rendered == "---\nname: tree-ring-memory\nlicense: MIT\ndescription: Example\n---\n# Body\nmetadata: keep this body text\n", "metadata filtering must preserve later fields and body")
    require(builder.public_skill(rendered) == rendered, "already-clean public front matter must remain unchanged")
    validate_public_skill(rendered)
    for invalid in (source, rendered.replace("license: MIT\n", "interface: invalid\n"), rendered.replace("name: tree-ring-memory\n", "name: tree-ring-memory\nname: duplicate\n")):
        try:
            validate_public_skill(invalid)
        except SystemExit:
            pass
        else:
            raise SystemExit("public skill validator accepted legacy, unknown or duplicate front matter")
    for invalid in (b'{}', b'{"interface":{"displayName":"wrong"}}', b'{"interface":{"display_name":"Tree Ring Memory","short_description":false,"default_prompt":"test"}}'):
        try:
            validate_public_skill_interface(invalid)
        except SystemExit:
            pass
        else:
            raise SystemExit("public skill validator accepted a missing or invalid interface")


def validate_codex_skills_only() -> None:
    repository_manifest = load_json(PLUGIN / ".codex-plugin" / "plugin.json")
    skills_manifest = load_json(CODEX_SKILLS_ONLY / ".codex-plugin" / "plugin.json")
    expected_manifest = copy.deepcopy(repository_manifest)
    expected_manifest["interface"]["shortDescription"] = "Durable memory for agents"
    require(skills_manifest == expected_manifest, "skills-only Codex manifest drifted from repository metadata")
    for unsupported in ("mcpServers", "apps"):
        require(unsupported not in skills_manifest, f"skills-only Codex ZIP must not declare {unsupported}")
    require("screenshots" not in skills_manifest.get("interface", {}), "skills-only Codex ZIP must not declare screenshots")
    require(1 <= len(skills_manifest["interface"]["shortDescription"]) <= 30, "public directory shortDescription must fit its 30-character limit")
    validate_public_skill_renderer()

    with tempfile.TemporaryDirectory() as temporary:
        first = Path(temporary) / "first.zip"
        second = Path(temporary) / "second.zip"
        for destination in (first, second):
            subprocess.run([sys.executable, str(CODEX_SKILLS_BUILDER), str(destination)], check=True)
        require(first.read_bytes() == second.read_bytes(), "skills-only Codex ZIP must be deterministic")
        with ZipFile(first) as archive:
            names = set(archive.namelist())
            prefix = "tree-ring-memory/"
            require(names and all(name.startswith(prefix) for name in names), "skills-only Codex ZIP needs one package root")
            manifest_name = prefix + ".codex-plugin/plugin.json"
            require(manifest_name in names, "skills-only Codex ZIP manifest is missing")
            built_manifest = json.loads(archive.read(manifest_name))
            require(built_manifest == skills_manifest, "skills-only Codex ZIP manifest is stale")
            require(
                not any(
                    marker in name
                    for name in names
                    for marker in ("/commands/", "/.claude-plugin/", "/packaging/")
                ),
                "skills-only Codex ZIP contains repository-only components",
            )
            for hook_name in ("codex-hooks.json", "codex-hook.sh"):
                archive_path = prefix + "hooks/" + hook_name
                require(archive_path in names, "public upload is missing its native lifecycle hook")
                require(archive.read(archive_path) == (PLUGIN / "hooks" / hook_name).read_bytes(), "public upload hook differs from the validated runtime hook")
            hook_mode = archive.getinfo(prefix + "hooks/codex-hook.sh").external_attr >> 16
            require(hook_mode & 0o111 != 0, "public upload hook script must remain executable")
            require(
                prefix + "skills/tree-ring-memory/SKILL.md" in names,
                "skills-only Codex ZIP is missing its skill",
            )
            source_skill = (PLUGIN / "skills/tree-ring-memory/SKILL.md").read_text(encoding="utf-8")
            built_skill = archive.read(prefix + "skills/tree-ring-memory/SKILL.md").decode("utf-8")
            validate_public_skill(built_skill)
            require(source_skill.split("\n---\n", 1)[1] == built_skill.split("\n---\n", 1)[1], "public upload must preserve the complete skill body")
            for key in ("name", "description", "license"):
                source_line = next(line for line in source_skill.split("\n---\n", 1)[0].splitlines() if line.startswith(key + ":"))
                require(source_line in built_skill.split("\n---\n", 1)[0].splitlines(), f"public upload changed skill {key}")
            agent_path = prefix + "skills/tree-ring-memory/agents/openai.yaml"
            require(agent_path in names, "public upload is missing its skill interface")
            agent_bytes = archive.read(agent_path)
            require(agent_bytes == (CODEX_SKILLS_ONLY / "skills/tree-ring-memory/agents/openai.yaml").read_bytes(), "public skill interface drifted from its profile")
            validate_public_skill_interface(agent_bytes)
            require(
                prefix + "assets/tree-ring-memory-logo.png" in names,
                "skills-only Codex ZIP is missing its declared assets",
            )


def validate_shared_contract() -> None:
    skill = PLUGIN / "skills" / "tree-ring-memory" / "SKILL.md"
    require_markers(
        ROOT / "skills" / "tree-ring-memory" / "SKILL.md",
        ["## DOX Persistence Compatibility",
            "DOX persistence requires Tree Ring CLI 0.15.11 or newer",
         "Older runtimes may preview with `--dry-run`, but must not persist DOX summaries"],
    )
    require_markers(
        skill,
        [
            "Runtime Bootstrap And Updates",
            "0.15.0 or newer",
            "--project --init --release latest --no-animation",
            "tree-ring update --check",
            "which -a tree-ring",
            "DOX Contract Flow",
            "## DOX Persistence Compatibility",
            "DOX persistence requires Tree Ring CLI 0.15.11 or newer",
            "Older runtimes may preview with `--dry-run`, but must not persist DOX summaries",
            "tree-ring dox sync --source-root <path> --dry-run",
            "Certification Boundary",
            "tree-ring integrations certify --source-root .",
            "tree-ring recall-quality --source-root .",
            "scripts/certify-tree-ring.sh",
            "does not run certification",
            "TREE_RING_COORDINATOR_TOKEN",
            "history-safe, no-echo",
            "configured-awaiting-proof",
            "needs-plugin",
            "same-host local-filesystem processes",
            "schema v3",
        ],
    )
    require_markers(
        PLUGIN / "commands" / "tree-ring-dox-sync.md",
        ["--dry-run", "Current source contracts are authoritative", "must not rewrite root or child `AGENTS.md` files", "Tree Ring CLI 0.15.11 or newer", "Older runtimes may preview, but must not persist DOX summaries"],
    )
    require_markers(
        PLUGIN / "commands" / "tree-ring-certify.md",
        ["tree-ring integrations certify", "tree-ring recall-quality", "repository-only", "does not execute the suite"],
    )
    require_markers(
        PLUGIN / "commands" / "tree-ring-update.md",
        [
            "tree-ring update --check",
            "preserve the active",
            "CLIs older than 0.15.0",
            "--root .tree-ring init",
        ],
    )
    require_markers(
        PLUGIN / "README.md",
        [
            "SessionStart`, `SubagentStart`, `Stop`, and `SubagentStop",
            "one agent-mediated memory checkpoint",
            "never inspects or persists `transcript_path`, `last_assistant_message`",
            "strict `tree-ring capture` command template",
            "normal-sensitivity candidate",
            "at most 10 seconds",
            "does not register prompt, tool, compaction, or `SessionEnd` hooks",
        ],
    )
    require_markers(
        PLUGIN / "PRIVACY.md",
        [
            "one agent-mediated memory checkpoint",
            "never inspects or persists `transcript_path`, `last_assistant_message`",
            "normal sensitivity",
            "strict `tree-ring capture`",
        ],
    )
    require_markers(
        PLUGIN / "SECURITY.md",
        [
            "`SessionStart`, `SubagentStart`, `Stop`, and `SubagentStop`",
            "never run as a `SessionEnd` or background recorder",
            "strict `tree-ring capture`",
            "accepts only normal sensitivity",
        ],
    )
    require_markers(
        skill,
        [
            "one synchronous, agent-mediated memory checkpoint",
            "never inspects or persists `transcript_path`, `last_assistant_message`",
            "up to three concise candidates",
            "strict `tree-ring capture` command template",
        ],
    )
    require_markers(
        PLUGIN / "commands" / "tree-ring-capture.md",
        [
            "## Lifecycle Stop Checkpoint",
            "tree-ring --root .tree-ring capture",
            "--operation-id auto-<checkpoint>-<1..3>",
            "--source-ref agent-checkpoint:<checkpoint>",
            "accepts normal sensitivity only",
        ],
    )
    require((ROOT / "scripts" / "certify-tree-ring.sh").is_file(), "source certification script is missing")
    require(not (PLUGIN / "scripts" / "certify-tree-ring.sh").exists(), "source certification suite must not be bundled")
    for filename in ("LICENSE", "PRIVACY.md", "SECURITY.md", "TERMS.md", "README.md"):
        require((PLUGIN / filename).is_file(), f"plugin {filename} is missing")
    require_markers(PLUGIN / "SECURITY.md", [CANONICAL_ADVISORY, CANONICAL_ISSUES])
    require_markers(PLUGIN / "PRIVACY.md", [CANONICAL_ISSUES])
    require_markers(PLUGIN / "TERMS.md", [CANONICAL_ISSUES])
    guidance_paths = [
        ROOT / "README.md",
        ROOT / "skills" / "tree-ring-memory" / "SKILL.md",
        ROOT / "templates" / "dox" / "AGENTS.md",
        ROOT / "docs" / "integrations" / "agent-skill.md",
        ROOT / "docs" / "protocol" / "memory-event.md",
        ROOT / "crates" / "tree-ring-memory-cli" / "src" / "agent_awareness.rs",
        skill,
    ]
    for path in guidance_paths:
        text = path.read_text(encoding="utf-8")
        require(UNSAFE_TOKEN_EXPORT not in text, f"unsafe token export remains in {path.relative_to(ROOT)}")
        require("history-safe, no-echo" in text, f"safe token guidance is missing from {path.relative_to(ROOT)}")
    for path in PLUGIN.rglob("*"):
        if path.is_file() and path.suffix in {".md", ".json"}:
            text = path.read_text(encoding="utf-8")
            require("[TODO:" not in text and "Local developer" not in text, f"placeholder remains in {path.relative_to(ROOT)}")
            require(
                "tree-ring-memory-codex-plugin/issues" not in text,
                f"stale support URL remains in {path.relative_to(ROOT)}",
            )


def validate_a0lite() -> None:
    meta = load_json(ROOT / "plugin.json")
    require(meta.get("name") == "terminallylazy/tree_ring_memory", "unexpected A0 Lite plugin ID")
    require(meta.get("a0lite") == ">=0.10.1,<1", "check A0 Lite host compatibility")
    require(meta.get("version") and meta.get("title") and meta.get("description"), "incomplete A0 Lite listing")
    extension = ROOT / "extensions/tree_ring.py"
    ast.parse(extension.read_text(encoding="utf-8"), filename=str(extension))
    require_markers(extension, ['@command("tree-ring"', '"extensions.agent.turn"',
                                '"tree_ring_recall"', '"tree_ring_capture"', '"--input-json-stdin"', '"Lifecycle"', '"temporary"'])
    require_markers(ROOT / "docs/integrations/a0lite.md", [meta["name"], "/tree-ring enable", "/tree-ring status"])


def main() -> None:
    validate_a0lite()
    validate_codex()
    validate_codex_skills_only()
    validate_claude()
    validate_shared_contract()
    print("Tree Ring Memory repository plugins and Codex skills-only ZIP validated")


if __name__ == "__main__":
    main()
