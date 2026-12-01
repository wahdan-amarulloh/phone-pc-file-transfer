---
status: accepted
---
# The Host is the only server; the Companion App connects outward

The Host is the only HTTP server. The Companion App keeps a persistent outbound WebSocket that carries control only (the Host asks it to list a folder, send a file, receive a file). All bytes move over ordinary HTTP requests the client makes to the Host, the same path the Web Client uses.

## Considered Options

- **A second HTTP server on the phone:** rejected because it needs a second port, discovery of the phone's changing address, and a second security surface.
- **Bytes over the WebSocket:** rejected so the Web Client and Companion App share one byte-moving path and the Host can measure progress at its own HTTP endpoints.

## Consequences

- The phone exposes nothing; only the Host needs an open port.
- Resume uses one rule in both directions: the receiver reports the bytes it already has and the sender continues from there.
- The Companion App needs a foreground service (and likely Wi-Fi and wake locks) so the control connection and Transfers survive screen lock.
