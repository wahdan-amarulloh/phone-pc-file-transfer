# Roadmap

## Milestones

- **M1: Host core plus the Web Client.** Shared Folder, password and Approval, QR, download and upload with progress and resume. The GPUI spike comes first.
- **M2: Companion App.** Pairing, the WebSocket, browsing Device Storage, Transfers over HTTP, mDNS discovery.
- **M3: Offers, the Change Permission switch, and polish.** Properties, drag-and-drop, "Send file…".

## Before M1

1. **Design the Host API contract — done.** [`docs/host-api.md`](host-api.md) specifies the HTTP/JSON routes, the Progress Feed, the Companion App WebSocket control messages, the Pairing handshake with its protocol version, and the client-visible Pairing, Approval, Session, revoke and rate-limiting rules.
2. **GPUI spike — passed.** A Windows window with a Table having per-row right-click menus, dragging a file between two panes, dropping OS files onto the window, and progress bars all work on the real window; exact versions are pinned and `Cargo.lock` is committed. The verdict and what was seen on the running window are on issue #2 and in [ADR 0003](adr/0003-gpui-for-the-host-window.md); the throwaway crate is `crates/host-window-spike`.
3. **Confirm the test seams — done.** Both seams are confirmed and the pending language is removed from [`docs/spec.md`](spec.md).

## Android spike (before M2)

- Cleartext HTTP opt-in in the network security config.
- Foreground service with Wi-Fi and wake locks, so Transfers survive screen lock.
- mDNS discovery, and its fallbacks (last-known address, manual entry, rescan).
- The "All files access" grant flow.

## Manual checklists

Run per milestone, for the parts with no automated seam.

- Windows Firewall prompt on first Start (allow Private networks), and the adapter picker choosing the right address.
- (M1, #38) Quit on close: closing the Host window exits the process, and a running Host is stopped and its port released. Checked on the running window by closing it and confirming the process exited and the Host URL stopped answering; no Start button exists yet, so a scratch build that started the Host at boot stood in for a running Host.
- (M1, #43) Connection screen: with the firewall allowed on Private networks (#40) and the Host started, a phone on the same network opens the URL the Connection screen shows in its browser and reaches the placeholder Web Client page. The adapter picker chooses the right address (the private-LAN adapter by default) and the address field reflects the actually bound port after any fallback.
- (M1, #44) Connection screen QR: with the Host started, a phone camera scans the on-screen QR, the decoded text equals the URL the address field shows (the same `http://<adapter-ip>:<bound-port>`, no pairing token), and opening it reaches the placeholder Web Client page. Switching the adapter re-renders a QR for the new address; stopping the Host replaces the QR with the "Start the server to show the QR code." note.
- (M1, #47) Web Client join page, with the Host started and its URL opened in a phone browser:
  - Approval off (toggled through the control face): joining lands in the connected view showing the Device's display name.
  - Approval on: joining shows the pending view ("Waiting for approval on the PC…"); after Approve on the PC the page reaches the connected view; after Deny it shows the denial and a working "Try again" that re-issues the pair request.
  - Sign-out returns to the join view, and the next `GET /api/session` is 401; after the Host stops and restarts, the still-open page detects the dead Session and offers rejoin.
- (M1, #59) Web Client password sign-in and QR token join, with a password set through the control face and the Host started:
  - Opening the URL shows the password form; entering the password once reaches the connected view and stays signed in across reloads until Sign out, which returns to the password form (the browser-session cookie keeps the Device signed in for the Session).
  - A wrong password shows the inline error and keeps the form; five wrong attempts within 60 s show "Too many failed attempts. Wait N seconds." using `retry_after_seconds`, with the form disabled until the countdown ends.
  - Scanning the Host's QR (or opening its URL with `?pair_token=…`) joins without typing the password and lands in the connected view; the token is single-use, so the page drops it from the URL.
  - Rescanning the same QR after Regenerate on the PC lands on the password form with the token-fallback explanation (the token was used, expired, or replaced).
  - With no password set, the join view is unchanged from #47: Join button only, Approval flow untouched.
- (M1, #60) Connection screen password card: with no password set the password card shows its unset state and "Set password" opens the inline form; entering and confirming a password flips the card to "Password set" and a phone opening the Host URL is asked for it (no Approval). "Remove password" opens the confirm step; after removing, a phone joining the Host URL follows the Approval toggle again, and a relaunch of the Host window still shows the unset card.
- (M1, #120) Web Client browse and download, with the Host started, at least one Shared Folder (with a subfolder, a file with a known size, and a large multi-gigabyte file) and a joined Web Client in a phone browser:
  - After joining (or on reload while signed in), the connected view lists the Shared Folders from `GET /api/roots` in the Host's order; tapping one opens its root listing.
  - A listing shows one level with name, human-readable size (folders none) and modified time; folders sort before files and names compare case-insensitively.
  - Opening a subfolder lists its level; Back walks up one level at a time and at the root returns to the Shared Folder list; the breadcrumb links jump to a walked level.
  - On the roots state the Shared Folders title and list are both visible; opening a level (a Shared Folder or a subfolder) hides both, leaving only the listing and its breadcrumb/Back; Back restores both when it returns to the roots state.
  - Tapping a file starts a download in the browser's own download manager under the name the Host's `Content-Disposition` carries, and a large file keeps downloading in the background while browsing continues.
  - A 400/403/404 listing reply (force one with a crafted `fetch` in devtools, e.g. `path=..%2F`) shows the API's `message` inline and the page stays navigable; ending the Session (or a Host restart) makes the next browse call return to the join view.
- A phone browser scans the QR code and downloads and uploads a multi-GB file; interrupt Wi-Fi mid-way and confirm it resumes.
- (M1, #121) Web Client page-tracked resumable download, with the Host started, a Shared Folder with a file of a few MB (small enough to interrupt by hand) and a joined Web Client in a phone browser (or desktop browser with devtools throttling):
  - A file row shows the plain download link (unchanged) plus a "Download with resume" action; the action adds a tracked row under the listing that counts the bytes this page holds while it runs.
  - Interrupt mid-download (turn off Wi-Fi, or kill the fetch in devtools): the row pauses instead of vanishing, keeps its byte count, and a Resume button appears.
  - Resume with the source unchanged: the Network panel shows the re-issued request carrying `Range: bytes=<held>-` and `If-Range: <etag>`, answered **206** with `Content-Range: bytes <held>-…/<size>`; the row continues to 100%, and the saved file opens and equals the source size.
  - Change the source between the interrupt and the resume (rewrite the file on the PC, so its size or modified time changes): the resume request is answered **200**, the row restarts from zero with a note that the file changed, and the saved file is one whole version, not a mix.
  - Force a 416 (in devtools, rewrite the file smaller after an interrupt so the held offset is past the end): the row restarts cleanly from zero instead of wedging.
  - The saved file carries the name from the Host's `Content-Disposition`, and a download that ends short of the recorded size shows an error on the row and saves nothing.
  - Ending the Session mid-download returns the page to the join view with no stuck row; a 400/403/404 on the tracked request shows the API's `message` on the row with a working Resume. (The page's own record is not persisted: reloading the page discards an unfinished tracked download.)
  - Open a row's `⋯` action sheet, then switch rows without closing it: the previous row's opener loses `aria-expanded` (no stale expanded-and-dead opener), and closing the sheet on an already-hidden sheet also leaves every opener unexpanded.
- (M1, #122) Web Client Host-driven download progress, with the Host started, a Shared Folder holding a file of a few hundred MB (long enough to watch tick) and a joined Web Client in a phone browser (or desktop browser with devtools):
  - Opening the browse view opens exactly one `EventSource` on `/api/events` (devtools Network shows the single `text/event-stream` request, with its `retry` and `snapshot`); signing out, joining again or stopping the Host closes it, and no second connection is opened while the first lives.
  - Starting a download (the file name link, or `⋯` → "Download with resume") adds a row to the "Host transfers" panel under the listing with the file's name, the Host's byte count and total — the same numbers the PC's Transfers panel shows at that moment, and never the page's own counters.
  - The row settles on Done at exactly the total; forcing a failure (e.g. making the source unreadable) shows the Failed state word and its reason, and the failed row stays until the Host stops listing it.
  - Reloading the page mid-download repopulates the panel from the snapshot, including a failed row.
  - Devtools → offline: the panel keeps its rows while the browser retries the stream; back online, the snapshot restores the rows. `size: null` (the folder zip, not in this slice) would render without a percentage.
  - Stopping the Host delivers `session.ended` with `host_stopped`: the stream closes, the page shows the stopped view, and no row hangs under the listing.
  - A done or cancelled row lingers about five seconds after its final event and then drops, like the Host's own list.
- (M1, #75) mDNS in the field: with the Host started (all interfaces), another machine on the same network browsing `_ppft._tcp.local.` (e.g. `dns-sd -B _ppft _tcp` on macOS, or an Android mDNS browser) sees the Host's machine name with the bound port and the `proto=1` and `host=<machine name>` TXT records; after Stop the service disappears. The advertisement-failure path is deliberately not automated — forcing a multicast-daemon failure portably is not cheap: with multicast blocked (firewall), Start must still succeed, serve the URL, and surface the failure on the control face. The ignored live-browse tests cover the same behaviour on one machine: `just mdns-live`.
- Right-click menus, drag between panes, OS file drop, and the progress bars behave as in the Figma designs. The GPUI spike's manual checks were recorded for its verdict in `crates/host-window-spike/README.md`.
- (M2, #81) Settings screen folder picker: with the Settings screen open, "Add folder…" opens the real OS folder picker; choosing a folder adds its canonical path as a Shared Folder row, cancelling changes nothing, and picking the same folder again adds nothing. Remove drops the row. The dialog opens off the UI thread so the window never crashes on the pick (issue #123, guarded headless by the picker running only after the click handler returns; the native dialog itself stays manual).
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
