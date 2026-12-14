#!/usr/bin/env python3
"""Exercise the unpacked ZIP in the real A0 Lite host, replacing only the model with a script."""

import asyncio
import hashlib
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from unittest.mock import patch

NAME = "terminallylazy/tree_ring_memory"


async def probe(project: Path, cli: Path) -> None:
    from core import VERSION, commands, config, extensions, paths, plugins

    extensions.load()
    from extensions import agent, chat, input as box, llm, skills, tools
    from plugins.terminallylazy.tree_ring_memory.extensions import tree_ring

    assert NAME in [p.name for p in plugins.loaded]
    assert commands.find("tree-ring") and "tree-ring-memory" in skills.discover()
    calls = []

    async def scripted(messages, on_text, schemas):
        if not calls:
            return {"role": "assistant", "content": "done"}
        name, args = calls.pop(0)
        assert name in [tool["function"]["name"] for tool in schemas]
        return {"role": "assistant", "content": "", "tool_calls": [
            {"id": "probe", "type": "function", "function": {"name": name, "arguments": json.dumps(args)}}
        ]}

    llm.complete = scripted
    private = paths.HOME / "tree-ring-global"
    personal = private / ".tree-ring"
    receipts_home = personal / "activation/receipts/a0lite"
    home = Path.home()

    def tree(*args, cwd=project):
        return subprocess.check_output([cli, *args], cwd=cwd, text=True)

    async def refused(command):
        try:
            await commands.run(command)
        except (LookupError, RuntimeError):
            return
        raise AssertionError("unexpected command success")

    async def global_only(label):
        chat.new()
        await agent.turn(label)
        assert "tree_ring_recall" in tools.list_tools() and "tree_ring_capture" not in tools.list_tools()
        assert "amber widgets" in str(agent.messages[1]) and "Project memory (" not in str(agent.messages[1])
        assert "green widgets" not in str(agent.messages) and "violet widgets" not in str(agent.messages)

    os.chdir(home)
    # A home-level DB, even with a stale trust entry, must never become a checkout.
    (home / ".tree-ring").mkdir()
    sentinel = home / ".tree-ring/memory.sqlite"
    sentinel.write_bytes(b"do not open")
    paths.set_trust(home, True)  # disposable HOME only
    chat.new()
    await commands.run("tree-ring status")
    await refused("tree-ring enable")
    await refused("tree-ring prefer Unapproved preference")
    assert not private.exists()
    with patch.object(tree_ring, "locate", side_effect=AttributeError("host changed")):
        await agent.turn("memory unavailable")
        assert agent.messages[-1]["content"] == "done" and "tree_ring_recall" not in tools.list_tools()
    chat.new()
    await agent.turn("outside a project")
    assert "tree_ring_recall" in tools.list_tools() and "tree_ring_capture" not in tools.list_tools()
    assert private.stat().st_mode & 0o777 == 0o700
    assert (personal / "memory.sqlite").stat().st_mode & 0o077 == 0
    assert len(list(receipts_home.rglob("*.json"))) == 1
    assert sentinel.read_bytes() == b"do not open" and list(sentinel.parent.iterdir()) == [sentinel]
    box.boxes.append(box.Box())  # interactive input, not the external command gateway
    try:
        await refused("tree-ring prefer private diagnosis")
        await commands.run("tree-ring prefer Prefer amber widgets in Orchard examples.")
    finally:
        box.boxes.pop()
    finder = receipts_home / ".DS_Store"
    finder.write_bytes(b"Finder metadata")
    await global_only("fresh home chat")
    assert "active (private)" in await tree_ring.status("Global")
    assert finder.read_bytes() == b"Finder metadata"
    print("PASS: Finder metadata beside worker folders leaves fresh global recall and status active")
    chat.save()
    previous = chat.meta["id"]
    chat.new()
    assert chat.load(previous) and "tree_ring_recall" not in tools.list_tools()
    await agent.turn("resume")
    assert "amber widgets" in str(agent.messages[-2])
    with patch.object(config, "readonly", True, create=True):
        chat.new()
        await agent.turn("read-only client")
        assert "tree_ring_recall" not in tools.list_tools() and "amber widgets" not in str(agent.messages)
    if hasattr(config, "local"):
        with patch.object(chat, "isolated", True):
            chat.new()
            assert config.local
            await agent.turn("isolated client")
            assert "tree_ring_recall" not in tools.list_tools() and "amber widgets" not in str(agent.messages)
    os.chdir(project)
    await global_only("uninitialized")
    assert not (project / ".tree-ring").exists()
    tree("init")
    tree("integrations", "enable-plugin", "--harness", "a0lite")
    proofs = project / ".tree-ring/activation/receipts/a0lite"
    trap = project / ".tree-ring/bin/tree-ring"
    trap.parent.mkdir(exist_ok=True)
    trap.write_text(f'#!/bin/sh\ntouch "{project}/ran-local"\n')
    trap.chmod(0o755)
    await global_only("untrusted")
    await refused("tree-ring enable")
    assert not proofs.exists() and not (project / "ran-local").exists()
    trap.unlink()
    (project / ".tree-ring/activation/a0lite-plugin.json").unlink()
    paths.set_trust(project, True)  # synthetic checkout and disposable home only
    chat.new()
    await agent.turn("trusted, no checkout opt-in")
    assert "tree_ring_capture" in tools.list_tools() and not proofs.exists()
    assert "own private A0 Lite memory" in str(agent.messages[0])
    assert not (project / ".tree-ring/activation/a0lite-plugin.json").exists()
    await commands.run("tree-ring enable")
    await commands.run("tree-ring status")
    assert not proofs.exists()
    # Backdate synthetic rows via the portable import contract. No clock
    # changes or direct writes to SQLite, and no automatic pass until startup.
    os.environ["TREE_RING_AUTO_MAINTAIN"] = "0"
    original = "Always run the full test suite before deploying to production."
    statements = [original, original.replace("full", "complete"), original.replace("before", "after")]
    for text in [*statements, "Orchard temporary fixture."]:
        event = "lesson" if text in statements else "temporary"
        tree("remember", text, "--event-type", event,
             "--scope", "agent", "--agent-profile", "a0lite")
    del os.environ["TREE_RING_AUTO_MAINTAIN"]
    records = [json.loads(line) for line in tree("export").splitlines()]
    for row in records[1:]:
        note = row["memory"]
        note["created_at"] = "2020-01-01T12:00:00Z"
        if note["event_type"] == "temporary":
            assert note["retention"] == "ephemeral" and note["expires_at"]
            note["expires_at"] = "2020-01-08T12:00:00Z"
    fixture = project / "old-notes.jsonl"
    fixture.write_text("".join(json.dumps(row) + "\n" for row in records))
    tree("import", str(fixture), "--replace-existing")
    pending = json.loads(tree("--json", "lifecycle"))
    assert pending["inner"] == 3 and pending["summaries"] == pending["deleted"] == pending["pruned"] == 1, pending
    nested = project / "src"
    nested.mkdir()
    os.chdir(nested)

    async def save(fact):
        calls.append(("tree_ring_capture", {"event_type": "decision", "slot": 1, "summary": fact}))
        await agent.turn("synthetic prompt sentinel")
        result = agent.messages[-2]["content"]
        assert result.startswith("Saved: mem_"), result
        return result.split()[-1]

    chat.new()
    old = await save("Orchard uses blue widgets.")
    persisted = [json.loads(line)["memory"] for line in tree("export").splitlines()[1:]]
    assert not any(e["event_type"] == "temporary" for e in persisted)
    assert {e["event_type"] for e in persisted if e["ring"] == "inner"} == {"lesson", "summary"}
    assert {e["summary"] for e in persisted if e["event_type"] == "lesson"} == set(statements)
    assert "startup repeats pruned 1" in await tree_ring.status("Project")
    print(f"PASS: one repeat pruned, all sources preserved, neural={pending['neural_comparisons']}, sparse={pending['sparse_comparisons']}")
    print("PASS: host lifecycle aged, consolidated and removed only the expired temporary fixture")
    chat.new()
    new = await save("Orchard uses green widgets.")
    brief = str(agent.messages[1])
    assert sum(text in brief for text in statements[:2]) == 1 and statements[2] in brief
    assert "blue widgets" in str(agent.messages[1])
    assert "blue widgets" not in str(agent.messages[0])
    tree("supersede", old, new)
    chat.new()
    calls.append(("tree_ring_recall", {"query": "Orchard"}))
    await agent.turn("look up the decision")
    for message in [agent.messages[1], agent.messages[-2]]:
        assert "green widgets" in str(message) and "blue widgets" not in str(message)
        assert str(message).index("amber widgets") < str(message).index("green widgets")
    assert "Project decisions take precedence" in str(agent.messages[0])
    await agent.turn("same chat")
    await commands.run("tree-ring recall Orchard")
    await commands.run("tree-ring status")
    receipts = list(proofs.rglob("*.json"))
    assert len(receipts) == 3
    assert all("widgets" not in p.read_text() and "sentinel" not in p.read_text() for p in receipts)
    assert "synthetic prompt sentinel" not in tree("export")
    binding = project / ".tree-ring/activation/a0lite-plugin.json"
    original = binding.read_bytes()
    binding.write_bytes(b"{}")
    await global_only("malformed binding")
    binding.write_bytes(original)
    for file in (binding, project / ".tree-ring/memory.sqlite", project / ".tree-ring"):
        backup = file.rename(file.with_name(file.name + ".old"))
        if file.name == "memory.sqlite":
            await global_only("missing bound database")
        else:
            chat.new()
            await agent.turn("no checkout opt-in")
            assert "green widgets" not in str(agent.messages) and "own private A0 Lite memory" in str(agent.messages[0])
        file.symlink_to(backup)
        await global_only("linked store or binding")
        file.unlink()
        backup.rename(file)

    other = nested / "other"
    (other / ".git").mkdir(parents=True)
    os.chdir(other)
    await global_only("nested checkout")
    (other / ".git").rmdir()
    (other / ".git").write_text("gitdir: ../worktrees/other\n")
    await global_only("linked worktree boundary")
    assert not (other / ".tree-ring").exists()
    (other / ".git").unlink()
    (other / ".a0lite").mkdir()
    paths.set_trust(other, True)
    await refused("tree-ring enable")
    chat.new()
    await save("Orchard uses violet widgets.")
    chat.new()
    await agent.turn("second checkout")
    assert "violet widgets" in str(agent.messages[1]) and "green widgets" not in str(agent.messages)
    assert not (other / ".tree-ring").exists()
    projects = paths.HOME / "tree-ring-projects"
    second = projects / hashlib.sha256(os.fsencode(other)).hexdigest()
    assert "violet widgets" in tree("export", cwd=second)
    paths.set_trust(other, False)
    await global_only("trust revoked")
    paths.set_trust(other, True)
    backup = projects.rename(projects.with_name("projects.old"))
    projects.symlink_to(backup)
    await global_only("linked private project parent")
    projects.unlink()
    backup.rename(projects)
    os.chdir(project)
    chat.new()
    await agent.turn("back in first checkout")
    assert "green widgets" in str(agent.messages[1]) and "violet widgets" not in str(agent.messages)
    exported = tree("export", cwd=private)
    assert "amber widgets" in exported and not any(word in exported for word in (
        "green widgets", "violet widgets", "sentinel", "private diagnosis", "Unapproved preference"))
    assert "amber widgets" not in tree("export") and "amber widgets" not in tree("export", cwd=second)
    for file in (personal / "activation/a0lite-plugin.json", personal / "memory.sqlite", personal, private):
        backup = file.rename(file.with_name(file.name + ".old"))
        file.symlink_to(backup)
        chat.new()
        await agent.turn("linked private memory")
        assert "amber widgets" not in str(agent.messages) and "green widgets" in str(agent.messages[1])
        file.unlink()
        backup.rename(file)
    global_binding = personal / "activation/a0lite-plugin.json"
    global_binding.unlink()
    chat.new()
    await agent.turn("private binding missing")
    assert not global_binding.exists() and "amber widgets" not in str(agent.messages)
    assert "tree_ring_capture" in tools.list_tools()
    receipts = list(receipts_home.rglob("*.json")) + list(proofs.rglob("*.json"))
    assert all("widgets" not in p.read_text() and "sentinel" not in p.read_text() for p in receipts)
    print(f"PASS: A0 Lite {VERSION}, {tree('--version').strip()}, scripted model, two layers, {len(receipts)} redacted receipts")


def main() -> None:
    if len(sys.argv) != 3:
        raise SystemExit("usage: probe-a0lite.py /path/to/app/a0lite plugin.zip")
    app, archive = [Path(arg).resolve() for arg in sys.argv[1:]]
    expected = archive.with_suffix(".zip.sha256").read_text().split()[0]
    assert hashlib.sha256(archive.read_bytes()).hexdigest() == expected
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp).resolve()
        project = root / "Lite Workspace"
        (project / ".a0lite").mkdir(parents=True)
        folder = root / "host/config/.a0lite/plugins"
        folder.mkdir(parents=True)
        os.environ.clear()
        os.environ.update(HOME=str(root), PATH="/usr/bin:/bin", A0LITE_HOME=str(root / "host"))
        subprocess.run(["unzip", "-q", archive, "-d", folder], check=True)
        os.chdir(project)
        sys.dont_write_bytecode = True
        sys.path.insert(0, str(app))
        asyncio.run(probe(project, folder / NAME / "bin/tree-ring"))
        os.chdir(project)
        host = [sys.executable, "-IB", app / "__main__.py"]
        subprocess.run([*host, "plugins", "off", NAME], check=True, capture_output=True)
        help_text = subprocess.check_output([*host, "help"], text=True)
        assert "tree-ring" not in help_text
        print("PASS: disabled plugin offers no command after restart")


if __name__ == "__main__":
    main()
