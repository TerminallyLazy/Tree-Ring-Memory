# Tree Ring Memory for Agent Zero Lite

This native plugin targets [A0 Lite](https://github.com/agent0ai/a0lite) 0.10.1 and 0.11.3
and the Tree Ring CLI with the `a0lite` adapter (0.15.18 in this build).
It is independent of Agent Zero's `tree_ring_memory` plugin, Codex hooks and
your selected model provider. No MCP server, Python packages or background
recorder are required.

## Install from GitHub

In A0 Lite, review and install the plugin, then reload:

```text
/plugins check TerminallyLazy/tree-ring-memory-a0lite
/plugins install TerminallyLazy/tree-ring-memory-a0lite
/reload
```

The published `@v0.1.0` is project-only. The two layers described below
require version 0.2.0 or later; check `/plugins` after reloading. If your
source still lists 0.1.0, use an offline build of this version instead.
The plugin ID after installation is `terminallylazy/tree_ring_memory`.
No changes to A0 Lite or its provider plugins are needed.

**Apple Silicon Mac:** the GitHub plugin includes its matching executable in
`bin/darwin-arm64/tree-ring`. For global memory on other systems build the
offline ZIP. Only a trusted project may fall back to an A0 Lite-capable CLI
in `.tree-ring/bin/` or on PATH. The upstream 0.15.14 CLI lacks
this adapter. See the [runtime build instructions](https://github.com/TerminallyLazy/tree-ring-memory-a0lite/tree/main/runtime)
for a source build. No dependencies are downloaded at plugin startup.

## Alternative: install the offline build

Download the [ZIP and SHA-256 checksum](https://github.com/TerminallyLazy/tree-ring-memory-a0lite/releases/latest).
Use the ZIP for your operating system and CPU. From the directory containing
one ZIP and its checksum, verify it and extract it into the **plugins** folder:

```sh
shasum -a 256 -c tree-ring-memory-a0lite-*.zip.sha256
unzip -n tree-ring-memory-a0lite-*.zip -d "$HOME/.a0lite/config/.a0lite/plugins"
```

For a custom A0 Lite home use its `config/.a0lite/plugins` instead. `-n` does
not overwrite an existing install; move an older `terminallylazy/tree_ring_memory`
folder aside before upgrading. The ZIP includes its own CLI at
`terminallylazy/tree_ring_memory/bin/tree-ring`. It does not replace a CLI on
PATH. Use this included binary for the commands below if your installed version
is older. Do not mix GitHub and ZIP installs in the same plugin folder.

## Global defaults

Send a message after `/reload`. The first turn creates a private directory at
`$A0LITE_HOME/tree-ring-global` (normally `~/.a0lite/tree-ring-global`, mode
0700). Only the globally installed, bundled CLI initializes and binds a new
store there. No home or project trust is needed. `~/.tree-ring`, project files
and CLI installations are untouched. An existing incomplete or linked store
is not repaired automatically.

Read-only workers and isolated chats (including resumed isolated chats) skip
both private stores and automatic maintenance. A trusted project with an
explicit checkout binding can still use its checkout store.

- `/tree-ring status` shows global and project recall separately, including
  whether the current chat got each brief. Status does not start recall.
- **Only you** can enter `/tree-ring prefer Use metric units in examples.` in
  the interactive A0 Lite input box. This submits one normal-sensitivity
  preference to the Rust capture guard. Test with `/tree-ring recall metric`
  or ask in a new chat. Do not enter secrets, personal data or project details:
  commands can remain in chat history, and global preferences are visible to
  your model provider across projects, even in untrusted folders.
- Model capture never writes to this store. It starts empty. Nothing from
  projects is promoted automatically. To set aside all global preferences,
  stop A0 Lite and move the whole `tree-ring-global` directory to private
  storage outside the instance. A new empty one is created on next use.

## Automatic project memory

In a project you have already trusted in A0 Lite, send a message. No init or
enable command is needed. The first turn creates a separate private store in
`$A0LITE_HOME/tree-ring-projects/<SHA-256 of the project path>` unless the
checkout has an explicit plugin binding. The plugin tells the model which
layers ran and prints a startup line per layer. `/tree-ring status` distinguishes
**private** and **checkout** storage, recall proof and delivery in this chat.
New chats in the same project use the same store. Moving a project or opening
a different worktree selects a different private store. No store is migrated.

The nearest `.git` (directory or file), `.tree-ring`, `.a0lite` or `AGENTS.md`
marks a boundary. A0 Lite must explicitly trust that folder. Review its files
and make your own trust decision; trust also permits code execution. If the
folder has no `AGENTS.md` or `.a0lite`, an empty `.a0lite/` there lets A0 Lite
ask. Home, A0 Lite state and untrusted checkouts have no project capture.
An unbound checkout database is left alone. An invalid explicit binding
blocks project memory rather than redirecting a write.

Opening a receipt folder in Finder can create a `.DS_Store` file. Plugin
0.4.1 bundles a CLI that ignores it. To update an older GitHub install, run
`/plugins update terminallylazy/tree_ring_memory` and reload if needed.
No store reset or new binding is needed.

## Daily maintenance

After successful startup recall the plugin checks each active layer independently,
including on the next turn if a chat crosses UTC midnight. `/tree-ring status`
shows the last daily counts separately from recall. No server, additional model
call or background recorder runs. Inactive stores catch up on the next active day.

- New decisions, lessons, corrections and preferences start in **cambium**.
  Eligible sources move to **outer** after seven days, then **inner** after
  four complete UTC weeks following their creation week. Weekly indexes link
  to the original records; they never replace the sources or duplicate claims.
- Warnings stay in **scar** and open ideas in **seed**. **Heartwood** still
  requires review. Ordinary memories do not acquire an expiry. Pinned, durable,
  sensitive, redacted, superseded or review-required records are left alone.
- For an explicitly short-lived project note the capture tool accepts
  `event_type: temporary` (seven days). Only expired temporary retention
  (`ephemeral` or `forget_after_date` with a valid expiry) qualifies for
  automatic deletion. Global preferences never receive this automatic TTL.
- Startup recall groups repeated decisions, preferences and lessons within
  each layer. Exact repeats need no model. Close English wording must pass
  ordered content checks and a local embedding comparison. The Mac build
  uses Apple's sentence model when available, with sparse word vectors as
  a portable fallback. Neither model requires provider credentials.
- `/tree-ring status` reports daily startup repeats pruned, neural and sparse
  comparisons, and expired deletions separately. The first count describes
  the daily index, not records deleted or tokens saved. Editing either source
  invalidates a pairing. Focused recall can still match the alternate wording.
  Use `tree-ring --json lifecycle` in a bound checkout for a read-only preview.

The host submits no memory content to maintenance. Rust only touches the
`a0lite` agent partition for that store's project alias. It never copies
project records to global memory or operates on another worker's memories.
Read-only workers, isolated chats and coordinated stores skip automatic maintenance. Failures
are reported separately and retried without disabling recall. To pause daily
maintenance, start A0 Lite with `TREE_RING_AUTO_MAINTAIN=0`. Basic recall
still groups fresh repeats between daily checks. An older CLI may report only
aging and expiry counts.

## Optional: use an existing checkout store instead

1. Start from the intended project root, not home or a plugin folder. If
   `.tree-ring` doesn't exist, review `tree-ring init --dry-run` before running
   `tree-ring init`. Init can publish other detected harness bridges. It never
   enables this plugin. Existing initialized projects do not need another init.
2. Start A0 Lite in that project or use `/cwd` to move there. `/reload` after
   installing. Check `/plugins` for `terminallylazy/tree_ring_memory`.
   Confirm this is the intended trusted project. Switching stores does not
   merge, copy or delete private memories.
3. Run `/tree-ring enable` once (or `tree-ring integrations enable-plugin
   --harness a0lite` from a shell, optionally with `--dry-run`). It creates only
   `.tree-ring/activation/a0lite-plugin.json`, not an instruction file, and
   preserves the base activation manifest, other hooks and existing memories.
4. Start a new chat and send a message. `/tree-ring status` or `tree-ring
   integrations status --verbose` shows the last verified receipt. A count of
   zero means recall ran but found no safe match. A receipt does not prove a
   model relied on the results. `/tree-ring recall <short phrase>` displays a
   focused search to the operator without creating startup proof.

A first turn after opening or resuming a chat attaches a bounded brief per
successful layer as data, not system instructions. Global preferences come
first, then project decisions. The agent is told to prefer project decisions
when they conflict and check authoritative sources. This is not automatic
conflict resolution. Focused search labels both layers in the same order.
A failure in one layer does not redirect writes to the other.

The host supplies the chat fingerprint, agent profile
`a0lite` and one checkpoint per turn. The model can call `tree_ring_recall`
for a focused search. Only after successful project recall can it call
`tree_ring_capture` for **zero to three** short,
normal-sensitivity facts per turn. Writes are agent-scoped and retry-safe by
slot. A new chat in the same checkout can see them. Other workers' agent notes
are not shared. Project-scoped records are shared by design. To test, have the
agent save a harmless project decision; ask about it in a fresh chat. Verify
both the answer and the receipt. Replace outdated decisions with a reviewed
same-scope correction using `tree-ring supersede OLD_ID NEW_ID`.

Tree Ring receives no transcript, prompts, provider credentials or tool logs.
The selected model provider and A0 Lite chat history **do** receive the brief,
tool calls and results. Use only safe phrases and facts. A0 Lite may retain
old messages when switching folders or disabling plugins: start a fresh chat
for a different project or to remove prior context. No store is auto-created
in the checkout, and project lookup stops at a linked worktree boundary too.

To pause the plugin use `/plugins off terminallylazy/tree_ring_memory` then
`/reload`. To withdraw just this project's binding, close its sessions and move
only `.tree-ring/activation/a0lite-plugin.json` out of the checkout. Do not
delete the database. A trusted project then uses its private A0 Lite store
again. To disable both layers turn the plugin off. A previously issued
receipt is historical evidence, not
a live check of whether A0 Lite still has the plugin enabled.
