# Phone–PC File Transfer

Working title. A Windows-first Rust app (the **Host**) that lets an Android phone and a PC move and browse files over the local network, with no cables, accounts, or cloud.

Start the Host, press Start, and it shows a URL and a QR code. A phone opens the **Web Client** in its browser with nothing to install. With the **Companion App** installed, the PC can also browse the phone's storage from a dual-pane Explorer. Vocabulary is defined in [`CONTEXT.md`](CONTEXT.md).

## Status

Design phase. There is no application code yet.

- Spec: [`docs/spec.md`](docs/spec.md) (79 user stories, implementation and testing decisions)
- Glossary: [`CONTEXT.md`](CONTEXT.md)
- Decisions: [`docs/adr/`](docs/adr/) (plain HTTP in v1, Host-only server, GPUI)
- UI design in Figma: 4 screens and a component library built, 6 states still to build. See [`docs/design/README.md`](docs/design/README.md)
- Plan: [`docs/roadmap.md`](docs/roadmap.md)
- Host API contract: [`docs/host-api.md`](docs/host-api.md) (HTTP/JSON routes, Progress Feed, WebSocket control messages, Pairing handshake)

## How it fits together

```
 Web Client (browser)  --HTTP-->  +----------------------------+  <--control (WebSocket)--  Companion App (Android)
                                  | Host (Windows)             |  <--bytes (HTTP)---------
                                  |  window (GPUI)             |
                                  |  host core (HTTP + WS)     |
                                  |  Shared Folders / Offers   |
                                  +----------------------------+
```

The Host is the only server. Clients connect inward; the phone exposes nothing. See [ADR 0002](docs/adr/0002-host-is-the-only-server.md).

## Repository layout

```
CONTEXT.md            domain glossary
CLAUDE.md             rules for coding agents
justfile              the `just check` guardrail (fmt, clippy, tests)
.githooks/            pre-commit hook that runs `just check`
docs/spec.md          the spec
docs/roadmap.md       milestones, spikes, checklists, open decisions
docs/adr/             architecture decision records
docs/design/          Figma links, component inventory, tokens, unbuilt states
Cargo.toml            Rust workspace (host-core only until the GPUI spike passes)
crates/host-core/     UI-free Host logic (skeleton)
companion-app/        Flutter Android app (not created yet; notes only)
web-client/           plain HTML + JS Web Client (not created yet; notes only)
```

## First steps

1. Run the GPUI spike described in [`docs/roadmap.md`](docs/roadmap.md).
2. Build M1 against the contract in [`docs/host-api.md`](docs/host-api.md).

Run `just check` before committing (formatting, clippy, tests). To enable the
pre-commit hook once per clone: `git config core.hooksPath .githooks`.

The Rust skeleton was written without a toolchain available, so run `cargo test` once to confirm it builds.
