---
status: accepted
---
# Axum on Tokio for the Host core

The Host core's network face is built with `axum` on the `tokio` runtime. Axum is a thin routing and extractor layer over `hyper` and the `tower` service stack, and it provides the three shapes `docs/host-api.md` needs: JSON request and response types, Server-Sent Events for the Progress Feed, and the WebSocket upgrade for the Companion App's control socket. Tokio supplies the runtime, TCP listener, timers, filesystem access and channels the rest of the Host core uses, so the Host core runs on a single executor.

The choice is pinned to exact versions (`axum = "=0.8.9"`, `tokio = "=1.54.1"`) and `Cargo.lock` is committed, matching the rule ADR 0003 set for GPUI. `host-core` depends on neither GPUI nor any other window toolkit: the Host window crate owns the UI and drives the core through its control face, and the core owns or accepts its runtime so it can run headless in tests and on its own runtime inside the GPUI process, whose UI executor stays separate.

## Considered Options

- **`hyper` without a framework:** rejected because routing, JSON extraction, SSE framing and the WebSocket upgrade would all be hand-written, and each is a correctness surface for a contract that already has to be tested.
- **`actix-web`:** rejected because it brings its own actor-based abstraction and a different extractor model over a Tokio runtime; a small codebase would carry two sets of runtime concepts, and `tower` middleware would not apply directly to streaming bodies.
- **`warp`:** rejected because its filter-composition style makes routes and shared state hard to read at this size, and it does not improve on axum's SSE or WebSocket ergonomics.
- **`rocket`:** rejected because its async streaming and WebSocket story is less direct for this contract, and its request-guard model follows its own conventions rather than the surrounding Tokio ecosystem.
- **`poem` or `salvo`:** viable alternatives with similar features, but with smaller ecosystems and less familiarity to the project than axum.
- **`async-std` or `smol` instead of Tokio:** rejected because the ecosystem the Host needs (hyper, the WebSocket implementation behind axum's `ws` feature, `tower`) is Tokio-first, and a second runtime would only add friction.

## Consequences

- One listener serves everything: the `/api` routes, the SSE Progress Feed at `GET /api/events`, the WebSocket upgrade at `GET /api/ws`, and the Web Client page at `/`. There is no second port (ADR 0002).
- Plain HTTP/1.1 needs no TLS setup (ADR 0001); axum's default server is enough. Adding HTTPS later is a transport change behind the same routes and needs a new ADR.
- File bytes move in HTTP request and response bodies, so Transfers are streaming `Body` values with backpressure; Range and resume are route logic, not a separate protocol (ADR 0002).
- SSE and WebSocket payloads share the Transfer payloads under the one `PROTOCOL_VERSION` (ADR 0004); axum's `Sse` and `WebSocketUpgrade` are the only transport-specific pieces.
- Session cookies ride the standard `Cookie` header; reading and issuing them is route or middleware logic, not a framework feature. A cookie helper crate is pinned only if the handler code needs one.
- The core exposes Start and Stop on its control face and reports the bound address, so tests start it in-process on an ephemeral port and the Host window runs it on a background runtime.
- Exact versions stay pinned with a committed `Cargo.lock`, as for GPUI (ADR 0003).