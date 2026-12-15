# Web Client — Design Spec (v1)

Saved as `docs/design/web-client.md`; tokens in `docs/design/web-client-tokens.json`. Extends the current page; it is not a redesign. The Host's dark visual language (Figma "Host desktop") is kept and given a light twin.
Plain HTML/CSS/vanilla JS, served as static files by the Host. Bytes move over plain HTTP on the LAN; the Progress Feed carries control data only.

## 1. Principles
1. **Host is the truth.** Progress comes from the Progress Feed; the page never invents state.
2. **One column first.** Phone is the baseline; wider screens add columns, not features.
3. **Never lose a Partial.** Every interruption offers Resume before Retry.
4. **Say what happened.** Show the API `message`; branch behaviour on `code`.
5. **No colour-only meaning.** Every state has a word and an icon.

## 2. Information architecture

```
Gate ── Host unreachable | Join (password?) | Pending (Approval)
App  ── Files (roots → listing) · Transfers (feed) · Offers (later)
End  ── Stopped | Session ended (session.ended reason)
```

| Screen / state | Trigger | Route / field |
|---|---|---|
| Boot | page load | `GET /api/host` (fail ⇒ Host unreachable); `GET /api/session` (401 `session_required` ⇒ Join) |
| Join | host.password_set true/false | `POST /api/session {password?}` |
| Join error | 401 `invalid_credential` / 429 `rate_limited` | show `message`; countdown from `retry_after_seconds` / `Retry-After` |
| Pending | Approval not yet given | poll `GET /api/session` |
| Roots | signed in | `GET /api/roots` |
| Listing | open Shared Folder | `GET /api/list/{root_id}?path=`; empty ⇒ empty note; 400/403/404 ⇒ inline banner |
| Transfers | feed snapshot | `GET /api/transfers` on load, then `GET /api/events` |
| Stopped | feed ends with `host_stopped`, or fetch fails after sign-in | rejoin |
| Session ended | `session.ended` | reasons `host_stopped` `revoked` `replaced` `left` ⇒ Join |

## 3. Layout and breakpoints

| Name | Width | Layout |
|---|---|---|
| Phone | < 600px | one column, `min(28rem,100%)`; bottom tab bar (Files, Transfers, Offers) |
| Tablet | 600–899px | centred column up to 40rem; tab bar stays |
| Desktop | ≥ 900px | two columns: Files left (flex), Transfers and Offers right (25rem); no tab bar; drop zone visible |

```
PHONE · Files                         PHONE · Transfers
┌────────────────────────┐            ┌────────────────────────┐
│ ▣ Phone–PC   ● Connected│            │ ▣ Phone–PC   ● Connected│
│ ⓘ Plain HTTP. Trusted… │            │ Transfers  2 active  1 ! │
│ Shared Folders [Upload]│            │ ↑ holiday-photos.zip    │
│ Shared Folders › Videos│            │ ▓▓▓▓▓▓▓▓░░ 176 of 200 MB│
│ NAME          SIZE  ⋯  │            │ Active            [✕]   │
│ 📁 Exports      —   ⋯  │            │ ↓ interview-take-3 Failed│
│ 🎞 trip-bali 4.2 GB ⋯  │            │ Size mismatch      [↻]  │
├────────────────────────┤            ├────────────────────────┤
│ Files | Transfers | Offers│          │ Files | Transfers | Offers│
└────────────────────────┘            └────────────────────────┘

DESKTOP
┌───────────────────────────────────────────────────────────┐
│ ▣ Phone–PC File Transfer                     ● Connected   │
├───────────────────────────────────┬───────────────────────┤
│ Shared Folders › Videos [Upload]   │ Transfers  rows…      │
│ ┌ Drop files to upload ──────────┐ ├───────────────────────┤
│ │ rows (34px)                     │ │ Offers (later)        │
└───────────────────────────────────┴───────────────────────┘

STATES: Join [name field · password field · Join] · Pending [spinner · message · Try again]
        Unreachable / Stopped / Ended [icon · title · body · primary button]
```

## 4. Components

| Component | Variants / states | Unbuilt or edge states |
|---|---|---|
| Connection pill | Connected, Pending, Signed out, Reconnecting, Unreachable, Ended | shows text + dot |
| Button | primary, secondary, danger, ghost; disabled, busy | Join busy while 429 countdown |
| Icon button | 36px; hover, focus, disabled; always `aria-label` | |
| Breadcrumb | segments as buttons; last is plain text (`aria-current`) | root only: no Back |
| File row | folder, file; selected; ⋯ actions | no size ⇒ "—"; long names truncate |
| Transfer row | queued, running, paused, stalled, failed, done, cancelled | done/cancelled leave the list; failed stay with Retry/Cancel |
| Progress bar | determinate (`role=progressbar`), indeterminate when `size` is null (zip) | queued shows an empty track |
| Drop zone | idle, drag-over, disabled (Host stopped) | desktop only; phone uses the picker row |
| File-picker row | "Choose files" (multiple) | selection list before start |
| Empty state | no Shared Folders, empty listing, no Transfers, no Offers | each has one next action |
| Inline error banner | warning, danger, info | one per area |
| Toast | success, info (auto-dismiss 5s, never for errors) | errors stay as banners |
| Action sheet | Download, Download as .zip | disabled hint: Rename and Delete unavailable |

## 5. Tokens

| Semantic | Light | Dark |
|---|---|---|
| background | #f6f7f9 | #14161a |
| surface | #ffffff | #1b1e24 |
| surface-raised | #f0f2f5 | #232730 |
| border | #dfe3ea | #2b303b |
| border-strong | #c4cad5 | #3a4150 |
| text | #14171c | #e7eaf0 |
| text-muted | #4a5365 | #a3abbb |
| accent | #0b66d0 | #4da3ff |
| accent-contrast | #ffffff | #0b1220 |
| success | #0f7a4a | #3dd68c |
| warning | #8a5a00 | #f5b544 |
| danger | #c0262d | #ff6b6b |
| focus-ring | #0b66d0 | #4da3ff |

Each status also has a subtle fill (see JSON). Type: system-ui; 11 / 12 / 13 / 14 / 15 / 20px; mono 12px for the address and password. Spacing: 2, 4, 6, 8, 10, 12, 16, 24, 32. Radii: 4, 6, 8, 10 (pill), 12 (sheet). Elevation: e1 `0 1px 2px #0003`; e2 sheet and toast `0 10px 28px #00000080`. Touch targets ≥ 36px (rows 44px on phone).

## 6. Behaviour

| Feature | Rule |
|---|---|
| Download (default) | Plain link to `/api/files/{root_id}/{path}`; the browser's download manager owns bytes and Cancel. The row shows Host-driven progress from `progress` events. |
| Download (in-page, where `showSaveFilePicker` exists) | `HEAD` first for size and ETag. Fetch with `Range: bytes=N-` and `If-Range: <ETag>`; write at offset N. 206 ⇒ append; 200 ⇒ source changed, restart from 0; 416 ⇒ fall back to a fresh download. Interrupted ⇒ paused row with Resume. |
| Resume trigger | Resume button, `online` event, or feed reconnect; uses the held byte count. |
| Upload start | For each file: `GET /api/receive/resume?name&size&modified_ms&folder` ⇒ match gives `bytes`; else `POST /api/receive`. 201 fresh, 200 resumed. Show `final_name` if it differs ("saved as name (2).ext"). |
| Upload bytes | `PUT /api/receive/{transfer_id}` with `X-Transfer-Offset` = held bytes, octet-stream body, sliced in sequential PUTs; next offset comes from each response. Final PUT returns `done`. |
| Queued | state `queued` ⇒ "Waiting for the Host"; re-check `GET /api/receive/{id}` after `poll_after_ms`. Do not PUT until `running`. |
| Cancel | Upload: `DELETE /api/receive/{transfer_id}` (204); on 409 `transfer_closed` just refresh. Download or zip: abort the fetch or leave to the browser. |
| 409 offset_mismatch | Read `bytes` from the body, continue from there; no message. |
| 409 transfer_not_running | Wait for `running`; show "Waiting for the Host". |
| 409 transfer_closed | Refresh row from feed; no error. |
| 413 payload_too_large | Failed: show `message`; offer Retry (starts a new Transfer). |
| 416 | Download restarts from 0; no message. |
| 507 storage_full | Failed, danger: show `message`; Retry disabled until the Host frees space (user retries manually). |
| 429 | Disable Join and count down `retry_after_seconds`. |
| Progress Feed | `snapshot` replaces local rows. `transfer` upserts a row; done/cancelled leave after 5s. `progress` updates bar text only. `offer.added/revoked` update Offers. `: keepalive` ignored; no event for 45s ⇒ Reconnecting, then reconnect (fresh snapshot). |
| Stalled | state `running` with `reason` `device_offline`, or no `progress` for 15s ⇒ "Stalled — waiting for the Device". |
| session.ended | Close feed, clear local state, show Session ended with reason text, then Join. |
| Zip (secondary) | `GET /api/zip/…`: indeterminate bar, label "Folder Transfer · can't be resumed"; drop ⇒ failed `cancelled_by_user`. |
| Reload | `GET /api/transfers` restores rows; failed rows keep Retry and Cancel. |

## 7. Accessibility
- All controls reachable by Tab; visible 2px focus ring; Escape closes the action sheet and returns focus.
- Icon buttons carry the row name in `aria-label`.
- One `aria-live="polite"` status region; announce state changes and 25% steps, never every tick.
- Progress bars use `role=progressbar` with `aria-valuenow`; indeterminate omits it.
- State always has text and an icon. `prefers-reduced-motion` removes spinners and transitions.
- Contrast ≥ 4.5:1 for text in both themes.

Announcements: "{name} uploading, 25 percent" · "{name} paused" · "{name} resumed" · "{name} uploaded" · "{name} downloaded" · "{name} failed: {message}" · "Waiting for the Host" · "Session ended".

## 8. STRINGS (single table)

```js
const STRINGS = {
 app: 'Phone–PC File Transfer', connected: 'Connected', pending: 'Pending', signedOut: 'Signed out',
 reconnecting: 'Reconnecting', unreachable: 'Unreachable', ended: 'Ended',
 httpNotice: 'Plain HTTP. Use only on networks you trust.',
 joinTitle: 'Join {host}', deviceName: 'Device name', password: 'Password', join: 'Join', signOut: 'Sign out',
 badPassword: 'Incorrect password. Repeated wrong attempts are slowed down.',
 rateLimited: 'Too many attempts. Try again in {s} seconds.',
 pendingTitle: 'Waiting for Approval', pendingBody: 'Confirm “{device}” on the PC. This page continues when it is approved.', tryAgain: 'Try again',
 unreachableTitle: 'Can’t reach the Host', unreachableBody: 'Check that this phone is on the same Wi‑Fi as the PC.',
 stoppedTitle: 'Host stopped', stoppedBody: 'Start the server on the PC, then rejoin. Partials can resume.', rejoin: 'Rejoin',
 endedTitle: 'Session ended',
 endedReason: { host_stopped: 'The Host stopped.', revoked: 'This Device was removed on the PC.', replaced: 'You joined from another browser.', left: 'You signed out.' },
 sharedFolders: 'Shared Folders', noRoots: 'Nothing shared yet', noRootsBody: 'Add a Shared Folder on the PC.',
 back: 'Back', emptyFolder: 'This folder is empty', emptyFolderBody: 'Upload files here, or go back.',
 name: 'Name', size: 'Size', actions: 'Actions for {name}',
 download: 'Download', downloadZip: 'Download as .zip', zipNote: 'Folder Transfer. It can’t be resumed.',
 readOnly: 'Rename and Delete are not available in the Web Client.',
 upload: 'Upload', uploadHere: 'Upload to the Receive Folder', chooseFiles: 'Choose files', dropZone: 'Drop files here to upload',
 transfers: 'Transfers', noTransfers: 'No Transfers yet', noTransfersBody: 'Uploads and downloads from this browser appear here.',
 active: 'Active', queued: 'Queued', paused: 'Paused', stalled: 'Stalled', failed: 'Failed', done: 'Done', cancelled: 'Cancelled',
 queuedNote: 'Waiting for the Host', stalledNote: 'Stalled — waiting for the Device', savedAs: 'Saved as {final_name}',
 resume: 'Resume', retry: 'Retry', cancel: 'Cancel', clearFinished: 'Clear finished',
 progress: '{bytes} of {size} · {pct}%', interrupted: 'Interrupted · resumes from {bytes}',
 storageFull: 'The PC is out of space.', offers: 'Offers', offersLater: 'Offers arrive in a later version.',
 live: { pct: '{name}, {pct} percent', paused: '{name} paused', resumed: '{name} resumed', up: '{name} uploaded', down: '{name} downloaded', fail: '{name} failed: {message}', ended: 'Session ended' }
};
```

## 9. Non-goals (not in v1)
Offers UI (placeholder only), zip polish, Rename/Delete/Change Permission actions, in-page theme toggle, TLS, text or clipboard sharing, accounts, search, thumbnails, drag-to-reorder, background sync, service worker, translations beyond the STRINGS table.

## 10. Key decisions
1. Browser-managed download is the default; in-page Range resume only where `showSaveFilePicker` exists.
2. The Progress Feed drives all progress; polling is a fallback only.
3. Uploads use sequential `PUT`s from the offset the Host reports.
4. Phone is one column with a tab bar; desktop adds a second column and a drop zone.
5. Light and dark share semantic tokens, with the dark values taken from the Host's Figma file.
