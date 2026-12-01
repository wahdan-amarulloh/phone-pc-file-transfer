# host-core

UI-free Host logic. No GPUI dependency, ever.

First test seam (see `docs/spec.md`): start a Host core in-process on an ephemeral port with temporary Shared Folders and a temporary Receive Folder, drive the control face (Start/Stop, Approval, Offers, revoke) and the network face with a test client that behaves like the Web Client or the Companion App.

The HTTP/JSON routes, Progress Feed and WebSocket message types are specified in `docs/host-api.md`; `lib.rs`'s `PROTOCOL_VERSION` is the version that contract defines. The implementation must match it.
