---
status: accepted
---
# One protocol version, and an SSE Progress Feed for the Web Client

The HTTP/JSON face and the Companion App's WebSocket share one protocol version, `host-core`'s `PROTOCOL_VERSION`. There is no `/v1` path segment and no second version number anywhere in `docs/host-api.md`. The Web Client follows the Progress Feed over Server-Sent Events at `GET /api/events`; the Companion App follows the same Transfer payloads over its control WebSocket. Both feeds carry control only, never file bytes.

## Considered Options

- **A path version (`/api/v1`) plus a separate WebSocket version:** rejected because two numbers drift. A client would have to match both, and a route rename would break it while the socket still worked.
- **Polling Transfer state from the Web Client:** rejected because a no-build page would need its own timer, progress would lag, and each poll would cost a request for every open page.
- **A second WebSocket for the Web Client:** rejected because it adds reconnection logic to a page whose JavaScript should stay small, and SSE already reconnects in the browser with `retry:`.
- **Sending progress over the Companion App's socket for the Web Client too:** rejected because the Web Client is not the Companion App; it has no socket and no pairing.

## Consequences

- Incompatibility fails closed and loudly: HTTP 426 with `incompatible_protocol`, or `hello.rejected` and close code 4001, both carrying `host_protocol_version` and `supported_protocol_versions`.
- Additive fields and new message types do not bump the version; a v1 client ignores what it does not know. A change a v1 client would misread does.
- Until a v2 exists there is no compatibility range: the rule is an exact match. A later v2 adds the range to `docs/host-api.md` §2.
- The Progress Feed is one-way. The Web Client cancels its own Device→Host Transfer through HTTP (`DELETE /api/receive/{id}`), not through the feed.
- One set of Transfer payloads is shared by the feed and the socket, so the PC, the Web Client and the Companion App always describe a Transfer the same way.