# Companion App (not created yet)

Flutter Android app for personal, sideloaded use. Create it with `flutter create` when M2 starts.

Responsibilities:

- Scan the Host's QR code, or enter the address manually, and keep a stored token after the first Pairing.
- Keep a persistent outbound WebSocket to the Host for control. Move all bytes with plain HTTP requests to the Host (see ADR 0002).
- Find the Host again via mDNS, then the last-known address, then manual entry or a rescan.
- Expose Device Storage to the Host through the "All files access" permission, with a Change Permission switch that is off by default (Rename, Delete and overwrite stay disabled until the phone owner turns it on).
- Run a foreground service so the connection and Transfers survive screen lock.
- Send a protocol version in the handshake and report an incompatible Host clearly.

Use Kotlin through platform channels only where plugins fall short (foreground service, storage access). Cleartext HTTP must be allowed in the Android network security config (see ADR 0001).

The handshake, protocol version, WebSocket messages and HTTP routes it must implement are in [`docs/host-api.md`](../docs/host-api.md).
