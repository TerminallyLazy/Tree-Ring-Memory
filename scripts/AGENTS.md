# scripts

## Purpose

Repository validation and release tooling.

## Ownership

Package validator, A0 Lite offline ZIP builder and isolated host probe, release archive builder and certification script; coordinate root install.sh and .github workflows here.

## Local Contracts

Release tag and binary version must agree. Published tarballs and plugin ZIPs require checksums and expected contents. Public plugin checks cover skill interface schema, omission of ignored front-matter metadata, unchanged instruction bodies, and directory listing limits. Preserve platform constraints and installation scope.

Keep the release binary and initialized project install within the 8 MiB certification
budget. Check all seven marker-only harness results as skips, including A0 Lite.

Verify A0 Lite aging, consolidation, expiry and reversible startup pruning with
synthetic portable records in the isolated host probe. Check isolated chats,
conflicting instructions and source preservation without changing a live store
or the system clock.

## Work Guidance

Read a script before running mutations or networked release steps. Keep exact-head evidence and distinguish unavailable external review from passing validation.

## Verification

`python3 scripts/validate-plugin-packages.py`; `sh -n install.sh scripts/package-release.sh scripts/certify-tree-ring.sh`.

A0 Lite: `python3 scripts/package-a0lite.py`, then run `scripts/probe-a0lite.py`
with the host package directory and ZIP. Use the host Python and a disposable
home. Test global defaults and project overrides separately, including failed
bindings. Scripted completions test delivery and tools, not actual model use.

## Child DOX Index

None. This document owns the full subtree.
