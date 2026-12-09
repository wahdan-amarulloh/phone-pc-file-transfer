# Roadmap

## Milestones

- **M1: Host core plus the Web Client.** Shared Folder, password and Approval, QR, download and upload with progress and resume. The GPUI spike comes first.
- **M2: Companion App.** Pairing, the WebSocket, browsing Device Storage, Transfers over HTTP, mDNS discovery.
- **M3: Offers, the Change Permission switch, and polish.** Properties, drag-and-drop, "Send file…".

## Before M1

1. **Design the Host API contract — done.** [`docs/host-api.md`](host-api.md) specifies the HTTP/JSON routes, the Progress Feed, the Companion App WebSocket control messages, the Pairing handshake with its protocol version, and the client-visible Pairing, Approval, Session, revoke and rate-limiting rules.
2. **GPUI spike:** a Windows window with a Table having per-row right-click menus, dragging a file between two panes, dropping OS files onto the window, and progress bars. Pin exact versions and commit `Cargo.lock`. If it fails, switch to Tauri v2 and update ADR 0003.
3. **Confirm the test seams — done.** Both seams are confirmed and the pending language is removed from [`docs/spec.md`](spec.md).

## Android spike (before M2)

- Cleartext HTTP opt-in in the network security config.
- Foreground service with Wi-Fi and wake locks, so Transfers survive screen lock.
- mDNS discovery, and its fallbacks (last-known address, manual entry, rescan).
- The "All files access" grant flow.

## Manual checklists

Run per milestone, for the parts with no automated seam.

- Windows Firewall prompt on first Start (allow Private networks), and the adapter picker choosing the right address.
- A phone browser scans the QR code and downloads and uploads a multi-GB file; interrupt Wi-Fi mid-way and confirm it resumes.
- Right-click menus, drag between panes, OS file drop, and the progress bars behave as in the Figma designs. Spike slices record their manual-check results in the checklists in `crates/host-window-spike/README.md`; the verdict slice reads them there.
- (M2) Lock the phone screen mid-Transfer; the Device stays connected or reconnects.
- (M2) Change Permission off disables Rename, Delete and overwrite on Device Storage.

## Defaults assumed without confirmation

- Settings live in the user's app-data folder.
- Device names: the Companion App reports its model name; Web Client Sessions show browser and address; both can be renamed.
- Properties shows size, modified time, and path.
- UI strings are English, kept in one place.
- The pairing token is single-use and short-lived, with a Regenerate button.

## Deferred

Text and clipboard sharing, HTTPS, a tray icon, OS shell integration, resumable folder zips, hashing, Play Store distribution, iOS, macOS and Linux.
