# Domain Docs

How the engineering skills should consume this repo's domain documentation when exploring the codebase.

## Before exploring, read these

- **`CONTEXT.md`** at the repo root. This is the project's domain glossary (Host, Device, Companion App, Web Client, Device Storage, Shared Folder, Offer, Receive Folder, Change Permission, Settings, Run State, Session, Pairing, Pairing Token, Device Token, Approval, Transfer, Folder Transfer, Partial, Explorer, Progress Feed), and `CONTEXT.md` requires its terms to be used exactly. This repo does not use `GLOSSARY.md`; `CONTEXT.md` is the glossary.
- **`docs/adr/`**: read ADRs that touch the area you're about to work in. The repo is single-context, so there are no per-package ADR directories.

If any of these files don't exist, **proceed silently**. Don't flag their absence; don't suggest creating them upfront. The `/domain-modeling` skill (reached via `/grill-with-docs` and `/improve-codebase-architecture`) creates them lazily when terms or decisions actually get resolved.

## File structure

Single-context repo:

```
/
├── CONTEXT.md           ← the domain glossary
├── docs/adr/
│   ├── 0001-plain-http-in-v1.md
│   ├── 0002-host-is-the-only-server.md
│   ├── 0003-gpui-for-the-host-window.md
│   └── 0004-one-protocol-version-and-sse-progress-feed.md
└── crates/
```

## Use the glossary's vocabulary

When your output names a domain concept (in an issue title, a refactor proposal, a hypothesis, a test name), use the term as defined in `CONTEXT.md`. Don't drift to synonyms it explicitly avoids (for example, don't write "upload"/"download" for a Transfer, "server"/"client" for the Host and a Device, or "share" for an Offer).

If the concept you need isn't in the glossary yet, that's a signal: either you're inventing language the project doesn't use (reconsider) or there's a real gap (note it for `/domain-modeling`).

## Flag ADR conflicts

If your output contradicts an existing ADR, surface it explicitly rather than silently overriding:

> _Contradicts ADR-0001 (plain HTTP in v1), but worth reopening because…_
