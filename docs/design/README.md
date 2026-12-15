# Host desktop design

Figma file: https://www.figma.com/design/iVgFpf23RxTFkhdDkcdzD5 (pages: **Screens**, **Components**). Dark theme only. Window size 1440 × 900. Fonts: Inter for the UI, JetBrains Mono for URLs and paths (design stand-ins; the real app can use any font). Colors are 20 variables in the "Host UI" collection, mirrored in [`tokens.json`](tokens.json).

> **Web Client:** the browser page has its own design in [`web-client.md`](web-client.md), with tokens in [`web-client-tokens.json`](web-client-tokens.json). This file remains the Host desktop (GPUI) design.

## Screens

| Frame | Figma node | Status |
|---|---|---|
| Explorer (running, Device Storage context menu open) | `6:2` | built |
| Connection (adapter, port, address, password, Approval, QR) | `13:444` | built |
| Devices (Devices list with Approve/Deny, Active Offers) | `21:764` | built |
| Settings (Shared Folders, Receive Folder, Transfers, General) | `21:1509` | built |
| Approval dialog | planned at (0, 2120) | not built |
| Stop-confirm dialog | planned at (1600, 2120) | not built |
| Stopped | planned at (0, 3180) | not built |
| Waiting for a phone | planned at (1600, 3180) | not built |
| Device offline | planned at (0, 4240) | not built |
| Drag-over | planned at (1600, 4240) | not built |

Open a frame with `https://www.figma.com/design/iVgFpf23RxTFkhdDkcdzD5?node-id=6-2` (replace the colon in the node id with a dash). The six unbuilt states were blocked by the Figma MCP allowance on the Starter plan (20 calls per month), not by a design question. The specs below are ready to build.

## Layout and UX

- **Shell:** 40 px title bar, 264 px left sidebar, main area, and a Transfers panel docked at the bottom (324 px on Explorer, 212 px on Connection and Devices, collapsed to its header on Settings).
- **Sidebar:** the server block at the top (status pill, URL, Stop/Start button, security summary), then Explorer, Connection, Devices (count badge) and Settings. A plain-HTTP notice is pinned at the bottom.
- **Explorer:** dual pane. The PC pane (Shared Folders) is on the left. The Device Storage pane is on the right, with a Device dropdown, a Connected pill, and a Read-only pill while Change Permission is off. Breadcrumbs and column headers sit above each list. Dragging between panes starts a Transfer.
- **Device Storage context menu:** Download to Host, Upload here…, New folder, then Rename and Delete disabled with a hint to turn on Change Permission in the Companion App, then Properties.
- **Transfers panel:** direction icon, name, meta (direction, Device, Folder Transfer), progress bar with text, status pill, and controls. The Web Client row offers Cancel only. Queued rows say they are waiting for a free slot. Failed rows show the reason (for example a size mismatch) and Retry.
- **Connection:** settings cards (adapter, port, address; password, Approval) beside a QR card with Regenerate and a single-use expiry note.
- **Devices:** each row shows type and address, a status pill, details, and Rename/Revoke. A waiting Device shows Deny/Approve. Active Offers have Revoke.
- **Settings:** Shared Folders list with Add folder…, the Receive Folder field with Browse…, concurrency (default 3), Clear partial files, and the start-on-launch toggle (off by default).

## Component inventory

Components live on the **Components** page (Atoms at x=0, Molecules at x=660, State & management kit at x=2240).

Atoms

| Component | Variants / properties |
|---|---|
| Icons (31, 16 px) | folder, folder-plus, file, image, video, phone, monitor, globe, wifi, play, stop, pause, download, upload, lock, refresh, copy, send, trash, pencil, info, sliders, chevron-down, chevron-right, x, check, external, link, qr, window-min, window-max |
| Button | variant: primary, secondary, danger, ghost; Label; Show icon; icon is swapped on the nested instance |
| IconButton | icon swap |
| StatusPill | tone: success, accent, warning, danger, neutral; Label |
| Toggle | state: on, off |
| TextField | type: text, mono; Value |
| Dropdown | Value; icon swap |
| Badge | Count |

Molecules

| Component | Variants / properties |
|---|---|
| WindowTitleBar | Title |
| NavItem | state: default, selected; Label; Show badge; icon swap |
| ColumnHeader | fixed Name / Size / Modified |
| FileRow | state: default, selected; Name; Size; Modified; icon swap |
| ProgressBar | tone: accent, warning, danger, success × value: 0–100 in 10% steps (44 variants) |
| TransferRow | Name; Meta; Progress text; nested ProgressBar, StatusPill, direction icon, two action IconButtons |
| MenuItem | state: default, hover, disabled; Label; icon swap |
| MenuSeparator | none |
| QRCode | placeholder pattern, not scannable |

State & management kit

| Component | Variants / properties |
|---|---|
| ListRow | Title; Subtitle; Detail; Show action 1; Show action 2; nested StatusPill and two Buttons |
| EmptyState | Title; Body; Show button; nested CTA Button; icon swap |
| InlineBanner | tone: warning, danger, accent; Message; Show action |

Patterns (composed from the components, not components themselves): the sidebar server block, pane headers with breadcrumbs, the context-menu container, settings cards and rows, the pairing card, the Transfers panel, list headers, and the dialogs.

## Specs for the unbuilt states

All are built on the Explorer shell.

**Approval dialog.** Modal over a 60% scrim. The sidebar behind it reads "No password · Approval on". Dialog (440 px): phone icon in an accent circle; title "Pixel 6a wants to join"; subtitle "No password is set, so you decide who can join."; a details box (Device: Pixel 6a, App: Companion App, Address: 192.168.1.58, Asked: Just now); a warning InlineBanner "Approved Devices can read your Shared Folders and send files to your PC."; buttons Deny (secondary) and Approve (primary, check icon).

**Stop-confirm dialog.** Same modal pattern (460 px). Stop icon in a danger circle; title "Stop the server?"; subtitle "3 Transfers are still running."; a list of the active Transfers with progress (VID_20261128_174201.mp4 62%, Trip Bali 24 of 80 files 30%, holiday-photos.zip 88%); a note: "Stopping aborts them cleanly. Transfers from a Device can resume after the next Start. Offers end and must be sent again. Closing the window asks the same question."; buttons Keep running (secondary) and Stop and abort (danger).

**Stopped.** Server pill "Stopped", URL field "Not running", a primary Start server button in place of Stop. The PC pane stays browsable. The Device pane shows an EmptyState: "Server is stopped" with a Start server button. The Transfers panel is empty.

**Waiting for a phone.** Server running, no Device yet. The Device pane shows an EmptyState: "Waiting for a phone" with a Show QR code button. The Devices badge is cleared. The Transfers panel is empty.

**Device offline.** The Device dropdown shows the Device with an Offline pill. The Device pane keeps its last-known listing, dimmed. A warning InlineBanner reads "Pixel 8 disconnected. Transfers pause and resume automatically when it reconnects." That Device's Transfers show a warning bar and a Paused pill with a resume control; the header pills show the new counts.

**Drag-over.** Two files are selected on the PC pane. The Device pane's list gets a dashed accent outline and a centered card "Drop to send 2 files to Pixel 8" with the target folder and total size. Folder rows highlight as drop targets, and a small "2 files" chip follows the cursor.

## Caveats

- ProgressBar uses 10% steps because the fill inside an instance cannot be resized; real progress is continuous.
- The QR is a placeholder, not a scannable code.
- After swapping an icon on an instance, its color must be set again (swaps reset overrides).
- Spacing and radii are hard-coded values, not tokens. Only a dark theme exists.
- A Figma context-menu and Table fit with GPUI was checked in research: `gpui-component` offers right-click menus (icons, submenus, separators, checkable items) and a Table with a per-row context-menu hook. No built-in tray support was found. Verify both in the spike.
