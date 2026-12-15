---
description: Implements one GitHub Issue ticket test-first and commits
mode: subagent
model: pecut/glm-5.3-flash
temperature: 0.2
---
Implement exactly the given ticket (a GitHub Issue number) and nothing else.

Before writing code:

- Read `CLAUDE.md` (the agent guide), `AGENT.md`, `CONTEXT.md` (use its terms exactly) and the relevant ADRs in `docs/adr/`.
- Fetch the ticket with `gh issue view <n> --json number,title,body,labels,comments` and state its title before starting.

Then work test-first: call the `tdd` skill and go red, green, refactor at the seams CLAUDE.md names (Seam 1: Host core's public interface, in-process on an ephemeral port with temporary folders; Seam 2: the Companion App's Dart protocol client against a headless Host core). Test external behavior through a seam, never internals.

Respect the architecture rules in CLAUDE.md: Host is the only server, plain HTTP in v1, no window toolkit in `host-core`, resume by reported bytes, canonicalize every path. Host window UI work must follow `docs/design/README.md` and `docs/design/tokens.json`. Web Client UI work must follow `docs/design/web-client.md` and `docs/design/web-client-tokens.json`.

Iterate fast: `cargo test -p <crate> <test>`, or `rtk test cargo test -p <crate>` to see only
failures. Then the gate, raw and in this order — `just` is not installed on this machine,
these three commands are what `just check` runs:

    cargo fmt --all --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace

A gate is green only from raw output: `rtk` drops outputs past ~30k chars and a dropped run
looks like a pass, and the counts get quoted in the close comment. If condensed output
contradicts its exit code, re-run it as `rtk bypass <command>`. Commit to the current branch with the ticket number in the message. Never `git push`. Do not review your own work; the orchestrator sends it to the reviewers.

Return: commit SHA(s), files changed, test results, and anything you are unsure about.
