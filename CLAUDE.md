# Agent guide

Read `CONTEXT.md` first and use its terms exactly (Host, Device, Companion App, Web Client, Device Storage, Shared Folder, Offer, Receive Folder, Change Permission, Session, Pairing, Pairing Token, Device Token, Approval, Transfer, Folder Transfer, Partial, Explorer, Progress Feed). The spec is `docs/spec.md`; the network contract is `docs/host-api.md`; decisions are in `docs/adr/`. The Host window design is `docs/design/README.md`, with the color tokens in `docs/design/tokens.json`; any Host window UI work follows it (layout, component inventory, unbuilt-state specs), and `crates/host-window-spike` is a throwaway reference, not a design source. The Web Client design is `docs/design/web-client.md`, with tokens in `docs/design/web-client-tokens.json`; any Web Client UI work follows it (plain HTML/JS, mobile-first, light/dark) and stays contract-driven against `docs/host-api.md`.

## Architecture rules

- `host-core` has no dependency on any window toolkit. The Host window lives in a separate crate (added after the GPUI spike).
- The Host is the only server. The Companion App holds an outbound WebSocket for control only. All bytes move over plain HTTP requests made to the Host (ADR 0002).
- Plain HTTP in v1 (ADR 0001). Do not add TLS without a new ADR.
- The Web Client is plain HTML and a little JavaScript, no build step, talking only to the Host's JSON API and its Progress Feed (ADR 0004), so it can be rewritten later.
- Resume uses one rule in both directions: the receiver reports bytes held, the sender continues. A Transfer succeeds only on a size match.
- Canonicalize every path. Refuse anything that resolves outside a Shared Folder, including through symlinks or junctions.
- Pin GPUI-related dependencies to exact versions and commit `Cargo.lock`.
- GPUI API lookups: read `docs/gpui-api-notes.md` before grepping the cargo registry; it caches verified builder and test-harness facts with source paths.

## Testing

- Test external behavior through a seam, never internals.
- Seam 1: the Host core's public interface (control face plus network face), in-process on an ephemeral port with temporary folders.
- Seam 2: the Companion App's protocol client (Dart), against a headless Host core.
- The GPUI window, the Web Client page, and Android-specific behavior are covered by spikes and manual checklists in `docs/roadmap.md`.

## Guardrails

- `just check` runs fmt, clippy and tests. The pre-commit hook and CI (`.github/workflows/ci.yml`) both run it; enable the hook once per clone with `git config core.hooksPath .githooks`. Without `just` the hook runs the same cargo checks directly.
- A concurrent process (automation or a sibling session) can commit or revert this repo mid-run: before committing, re-verify your edits are still in the worktree (`git status --porcelain` on your paths); if a hook failure reports "no changes added" after its checks passed, they were reverted — re-check before re-staging.

## Not decided yet

- Nothing outstanding: the GPUI spike passed on Windows (ADR 0003), so GPUI carries the Host window; Tauri v2 stays the documented fallback.

## Agent skills

### Issue tracker

Issues live as GitHub Issues in this repo, managed with the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

Default five roles: `needs-triage`, `needs-info`, `ready-for-agent`, `ready-for-human`, `wontfix`. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context. The glossary is `CONTEXT.md` at the repo root; decisions are in `docs/adr/`. See `docs/agents/domain.md`.
