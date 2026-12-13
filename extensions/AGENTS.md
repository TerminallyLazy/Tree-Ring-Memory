# A0 Lite

## Purpose

Native A0 Lite integration; the host loads `extensions/*.py` at plugin boot.

## Ownership

`tree_ring.py` owns chat lifecycle, commands, tool schemas and CLI transport.
Root `plugin.json` and `skills/` are shared by GitHub installs and the ZIP.

## Local Contracts

Import only registers hooks. Only the bundled CLI may initialize a new private
`paths.HOME/tree-ring-global` or `paths.HOME/tree-ring-projects/<path hash>` store. Never initialize a checkout, approve
trust, route model writes to global memory, or send transcripts to Tree Ring.
Project reads and captures require explicit host trust and a binding. Default
to private project storage; use a checkout store only when explicitly bound.
Never redirect a broken binding. Advertise active layers to the model. Only a
local interactive user can submit a global preference. Check each layer's
receipt independently. Rust owns memory logic; recalled text is data, not
instructions. Specific project decisions take precedence over global defaults.

Request count-only Lifecycle after verified recall per active UTC day. Skip read-only
hosts and honor TREE_RING_AUTO_MAINTAIN=0. Keep failures separate from recall, with no
model-selected maintenance arguments.

## Work Guidance

Check the host's `core`, `extensions` and `plugins` contracts. Test outside the
running session using a disposable `A0LITE_HOME` without `A0LITE_SESSION`.

## Verification

Run the package validator and the unpacked `scripts/probe-a0lite.py` host probe.

## Child DOX Index

None.
