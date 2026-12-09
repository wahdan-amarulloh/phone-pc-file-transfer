# Phone–PC File Transfer: spec

## Problem Statement

I want to move files between my Windows PC and my Android phone over the same Wi-Fi network without cables, accounts, or cloud uploads. Today that means cables, messaging apps, or cloud storage, which is awkward for large files and often routes my data through a third party. I also want to sit at the PC and browse and manage the files on my phone, and I want the phone to be able to pull files from the PC. For big files (multi-gigabyte videos) I need a visible progress bar and a reliable way to continue where a transfer stopped when Wi-Fi drops.

## Solution

A Windows app, the Host, that I start when I need it. When I press Start it runs a small server on its own port and shows a URL and a QR code. Any Android phone on the same network can scan the code and open the Web Client in its browser, with nothing to install, to download from my chosen Shared Folders and upload files to the PC.

For full two-way use I install the Companion App on my phone. Once paired, it keeps a connection to the Host so I can browse the phone's storage from a dual-pane Explorer on the PC, drag files between the two, and use right-click menus. Every Transfer shows progress, can be paused and resumed, and continues after an interruption. Access is protected by an optional password or, with no password, by Approval on the PC. The Host only ever exposes the folders I choose and the files I explicitly offer, and the phone only exposes its storage while I run the Companion App and allow it.

## User Stories

Starting and connecting

1. As a Host user, I want to press Start to launch the server only when I choose, so that nothing is reachable on my network until I decide.
2. As a Host user, I want the server to use its own fixed port that I can change in settings, so that it does not collide with other tools and my firewall rule stays stable.
3. As a Host user, I want the Host to fall back to another free port automatically when mine is busy, so that Start does not simply fail.
4. As a Host user, I want to pick which network adapter's address is used, defaulting to my private LAN adapter, so that the URL works on my phone even with a VPN or virtual adapters present.
5. As a Host user, I want a URL and a QR code for the selected adapter, so that my phone can connect without typing an address.
6. As a Host user, I want to regenerate the pairing token and QR code, so that an expired or leaked code can be replaced.
7. As a Host user, I want an optional password, so that only people I trust can join.
8. As a Host user, I want each new Device to need my Approval on the PC when no password is set, so that a stranger on the Wi-Fi cannot join silently.
9. As a Host user, I want to turn Approval off, so that joining is frictionless on a network I trust.
10. As a Host user, I want my password stored only as a hash, so that it cannot be read back from my settings.
11. As a Host user, I want repeated wrong password attempts to be rate-limited, so that the password cannot be brute-forced from the Wi-Fi.
12. As a Host user, I want a clear notice that the connection is plain HTTP, so that I only use the Host on networks I trust.
13. As a Host user, I want the first Start's Windows Firewall prompt explained (allow Private networks), so that my phone can actually reach the Host.

Web Client

14. As a Web Client user, I want to open the URL, or scan the QR code with my camera, in my phone's browser with nothing to install, so that I can transfer files immediately.
15. As a Web Client user, I want to enter the password once and stay signed in for the Session, so that I do not retype it for every file.
16. As a Web Client user, I want to see the Shared Folders and their contents, so that I can choose files to download.
17. As a Web Client user, I want downloads handled by my browser's own download manager, so that large files keep going in the background.
18. As a Web Client user, I want to resume an interrupted download, so that I do not restart a multi-gigabyte file from zero.
19. As a Web Client user, I want to upload files to the Host with a progress bar, so that I know how long it will take.
20. As a Web Client user, I want to cancel an upload in progress, so that I can stop a mistaken selection.
21. As a Web Client user, I want to resume an interrupted upload, so that a dropped connection does not cost me the whole file.
22. As a Web Client user, I want to download a whole folder as one zip, so that I can get many files in a single tap, accepting that it does not resume in v1.
23. As a Web Client user, I want to see Offers addressed to me, so that I can fetch files the PC user sent.
24. As a Web Client user, I want download progress shown in the page too, driven by the Host, so that progress is consistent with what the PC shows.
25. As a Web Client user, I want a clear message when my Session has ended because the Host stopped, so that I know to rejoin.

Companion App

26. As a Companion App user, I want to scan the QR code inside the app to pair, so that connecting needs no typing.
27. As a Companion App user, I want the app to remember the Host after the first Pairing, so that I do not rescan every time.
28. As a Companion App user, I want the app to find the Host again when the PC's address changes (discovery, then last-known address), so that reconnecting is automatic where possible.
29. As a Companion App user, I want to enter the Host address manually or rescan the QR code when discovery fails, so that I can always get back in.
30. As a Companion App user, I want the connection to stay alive when my screen locks, so that the PC can keep browsing and Transfers can finish.
31. As a Companion App user, I want to grant "All files access" once, so that the Host can browse my storage.
32. As a Companion App user, I want to see whether I am connected, to which Host, and my active Transfers, so that I know what is happening.
33. As a Companion App user, I want to cancel, pause, resume, and retry Transfers from the phone, so that I stay in control from either side.
34. As a Companion App user, I want an "Allow Host to change files" switch (Change Permission), off by default, so that the PC cannot rename, delete, or overwrite my files unless I allow it.
35. As a Companion App user, I want to disconnect from the Host, so that I can end access at any time.
36. As a Companion App user, I want to pull files from the Host's Shared Folders and from Offers inside the app, so that the app is complete on its own.
37. As a Companion App user, I want a clear message when the Host's protocol version is incompatible, so that I know to update one side.

Explorer and menus

38. As a Host user, I want a dual-pane Explorer with my Shared Folders on the left and the selected Device's storage on the right, so that I can see both sides at once.
39. As a Host user, I want a Device dropdown above the right pane, so that I can switch between connected Devices.
40. As a Host user, I want to right-click a file on the PC pane for Send to Device, Show in Windows Explorer, New folder, Rename, Delete (to the Recycle Bin), and Copy path, so that common actions are one click away.
41. As a Host user, I want to right-click an item in Device Storage for Download to Host, Upload here, New folder, and Properties, so that I can manage the phone from the PC.
42. As a Host user, I want Rename, Delete, and overwrite on Device Storage disabled, with a hint, unless Change Permission is on, so that I understand why they are unavailable.
43. As a Host user, I want to drag a file between the panes to start a Transfer, so that moving files feels natural.
44. As a Host user, I want to send a file from anywhere on the PC through "Send file…" or by dropping it onto the window, so that the Explorer never has to become a general PC browser.
45. As a Host user, I want Properties to show size, modified time, and path, so that I can check what I am about to move.
46. As a Host user, I want to manage Shared Folders and the Receive Folder in settings, so that I decide what is exposed and where incoming files land.
47. As a Host user, I want the PC pane rooted at the Shared Folders and Receive Folder, so that no view of the Host ever exposes my whole disk.

Offers

48. As a Host user, I want "Send to Device" to create an Offer for one specific Device without copying the file, so that a multi-gigabyte file does not use more disk space.
49. As a Host user, I want to see and revoke active Offers, so that a file I offered is not available longer than I intend.
50. As a Host user, I want an Offer to stay valid, and resumable, until I revoke it or the Host stops, so that an interrupted fetch can continue.

Transfers

51. As a user, I want each file Transfer to show its name, direction, size, and progress, so that I can follow it.
52. As a user, I want a folder moved as a Folder Transfer with combined progress and per-file resume, so that a large folder survives interruptions.
53. As a user, I want up to 3 Transfers to run at once with the rest queued in order, so that Transfers do not starve each other on Wi-Fi.
54. As a Host user, I want to change the concurrency limit in settings, so that I can tune it for my network.
55. As a user, I want to pause, resume, cancel, and retry Transfers on the Host and in the Companion App, so that I can react to a changing situation.
56. As a user, I want a Transfer to continue where it stopped in both directions, so that a dropped connection never means starting over.
57. As a Host user, I want Device→Host Transfers to resume even after I restart the Host, so that a long pull from the phone is not lost.
58. As a Host user, I want unfinished files kept as Partials in the Receive Folder and cleaned up after 7 days, so that disk space does not fill with abandoned fragments.
59. As a Host user, I want a "Clear partial files" button in settings, so that I can reclaim space immediately.
60. As a Host user, I want a name collision in the Receive Folder auto-renamed (for example, `name (2).ext`) and never silently overwritten, so that I never lose a file.
61. As a Host user, I want illegal Windows characters in a phone filename replaced with `_` and the final name shown in the Transfer row, so that Android files always arrive and I can see what they were called.
62. As a user, I want a Transfer to fail when the final size does not match, so that a corrupted file is never reported as done.
63. As a user, I want a Transfer to fail when the source file changed mid-Transfer, so that I never get a mixed-up file.
64. As a user, I want modified times preserved in both directions, so that photos and videos keep their order.
65. As a Host user, I want the Transfers panel's progress to come from the Host's own byte counts, so that it reflects reality on both sides.

Security and devices

66. As a Host user, I want every path canonicalized and anything resolving outside a Shared Folder refused, including through symlinks or junctions, so that a Device can never read or write outside the folders I chose.
67. As a Host user, I want a Devices list with names (the phone's model for the Companion App, browser and address for the Web Client) that I can rename, so that I can tell Devices apart.
68. As a Host user, I want to revoke a Device so it must pair again, so that I can cut off a lost or untrusted phone.
69. As a Host user, I want several Devices connected at once, so that more than one phone can use the Host.
70. As a Host user, I want Web Client Sessions to end when the Host stops, so that nothing lingers after I shut down.

Lifecycle and settings

71. As a Host user, I want a confirm dialog listing active Transfers before Stop or quit, then a clean abort, so that I never kill a transfer by accident.
72. As a Host user, I want closing the window to quit the Host, so that nothing runs in the background that I cannot see.
73. As a Host user, I want an optional "start server on launch" setting, off by default, so that I can choose convenience on my own PC.
74. As a Host user, I want my settings to persist across launches, so that I do not reconfigure each time.

Developer-facing

75. As a developer, I want the Host core to have no dependency on the window toolkit, so that the window can be replaced if the toolkit proves unstable.
76. As a developer, I want the Web Client to be static files talking only to a documented JSON API and Progress Feed, so that I can rewrite it later without touching the Host.
77. As a developer, I want the window toolkit dependencies pinned to exact versions with a committed lockfile, so that builds are reproducible.
78. As a developer, I want the Companion App handshake to carry a protocol version, so that incompatible versions fail clearly instead of strangely.
79. As a developer, I want all UI strings kept in one place in English, so that translation can be added later.

## Implementation Decisions

Architecture and modules

- The Host is a Windows-first Rust desktop application with two parts: a Host core and a Host window.
- The Host core is UI-free. It contains the network server (HTTP plus WebSocket), the Session and Device registry, Pairing and authentication, Shared Folder access, the Transfer engine, Offers, and the mDNS advertiser. Its public interface has a network face (what clients use) and a control face (what the window and tests use: start, stop, Approval, Offers, Shared Folder and Receive Folder settings, revoke, list Transfers and events).
- The Host window uses GPUI through `gpui-component`, pinned to exact versions with a committed lockfile. It provides a left sidebar (Connection, Devices, Settings, Start/Stop), a dual-pane Explorer, a Transfers panel docked at the bottom, and right-click context menus. There is no tray icon.
- A spike precedes M1 development: a Windows window with a Table having per-row right-click menus, dragging between panes, dropping OS files onto the window, and progress bars. The spike passed on Windows (ADR 0003); Tauri v2 stays the documented fallback toolkit.
- The Web Client is plain HTML plus a little JavaScript with no build step, served from files embedded in the Host binary, talking only to the Host's JSON API and Progress Feed so it can be replaced wholesale.
- The Companion App is a Flutter Android app with Kotlin platform channels only where plugins fall short (foreground service, storage access). It is for personal sideloaded use and relies on the "All files access" permission.

Connection model

- The Host is the only server. Nothing on the phone listens.
- The Companion App keeps a persistent outbound WebSocket to the Host that carries control only: the Host asks it to list a folder, send a file, receive a file, rename, delete, and so on.
- All bytes move over plain HTTP requests that the client makes to the Host, the same path the Web Client uses. For a Host→Device Transfer the app fetches from the Host (with Range). For a Device→Host Transfer the app sends to the Host, and the Host tells it how many bytes it already has so it continues from there. The Host measures progress at its own HTTP endpoints.
- The Web Client receives progress for downloads from a Host-driven progress feed in addition to its own upload progress.

Pairing, authentication, and network

- Transport is plain HTTP in v1. The Companion App must opt into cleartext traffic in its Android configuration.
- Password is optional. When set: hashed at rest, a session cookie after login, and rate-limiting on failed attempts. When not set: a new Device needs Approval on the PC, controlled by a toggle.
- The QR code is generated for the selected adapter. It carries the bare URL, or the URL plus a single-use, short-lived token when a password is set. A Regenerate control sits beside it.
- The default port is fixed, in the high range, configurable, with automatic fallback if busy. The Host binds all interfaces and offers an adapter picker that defaults to the private-LAN adapter.
- After the first Pairing the Companion App stores a token. It finds the Host again through mDNS discovery, then the last-known address, then manual entry or a rescan. The Host's Devices list can revoke the token.
- Web Client Sessions end when the Host stops. Multiple Devices can be connected at once.
- The Companion App handshake carries a protocol version number; an incompatible version is reported clearly.

Visibility and path safety

- A Device sees only the Shared Folders (one or several, chosen by the Host user) and the Offers addressed to it. Incoming files land in the Receive Folder, which defaults to a subfolder of a Shared Folder and is configurable.
- An Offer is created by "Send to Device", served in place (no copy) by an unguessable link bound to one Device, and stays valid and resumable until revoked or the Host stops.
- Every path is canonicalized; anything that resolves outside a Shared Folder, including through a symlink or junction, is refused.

Transfers

- A Transfer is one file in one direction. A folder is a Folder Transfer: a group of per-file Transfers with combined progress, each independently resumable. The Web Client alone gets a streamed zip for folder downloads, labelled non-resumable in v1.
- Resume works in both directions with one rule: the receiving side reports the byte count it already holds and the sender continues from there.
- A Partial is the unfinished file in the Receive Folder (a `.part` name) with a small sidecar. The same Transfer means the same Device, source path, size, and modified time; if the source changed, restart from zero.
- Resume survives a Host restart for Device→Host Transfers and for Shared Folder pulls (stateless with Range). It does not survive a restart for Offers; make a new Offer.
- Stale Partials are removed after 7 days, and a "Clear partial files" control exists in settings.
- A collision in the Receive Folder is auto-renamed (`name (2).ext`); nothing is silently overwritten. Illegal Windows characters are replaced with `_`, and the final name is shown in the Transfer row.
- A Transfer succeeds only when the final size matches. A source file that changes mid-Transfer fails it. There is no hashing in v1; a SHA-256 under Properties may come later. Modified time is preserved in both directions.
- Up to 3 Transfers run at once (a setting) and the rest queue in order. The Host and the Companion App offer Cancel, Pause/Resume, and Retry. The Web Client offers Cancel on uploads only; its downloads belong to the browser's download manager.

Explorer, menus, and Change Permission

- The Explorer is dual-pane: the PC pane is rooted at the Shared Folders and the Receive Folder, the right pane shows the selected Device's storage with a Device dropdown above it. Dragging between panes starts a Transfer. Files from elsewhere on the PC enter through "Send file…" or by dropping onto the window.
- Host menu: Send to Device, Show in Windows Explorer, New folder, Rename, Delete (to the Recycle Bin), Copy path.
- Device Storage menu: Download to Host, Upload here, New folder, Properties. Rename, Delete, and overwrite are disabled unless the Device owner has turned on Change Permission in the Companion App (off by default). Adding files and folders is always allowed.

Lifecycle and settings

- The server starts only when Start is pressed; "start on launch" is an optional setting, off by default. Closing the window quits the Host. Stopping or quitting with Transfers active shows a confirm dialog listing them, then aborts them cleanly.
- Persisted state: settings (port, selected adapter, Shared Folders, Receive Folder, password hash or none, Approval toggle, start-on-launch, concurrency limit), known Companion App Devices (identifier, display name, hashed token), and each Partial's sidecar (Device identifier, source path, size, modified time, bytes received). Not persisted: Web Client Sessions, Offers, the queue.

Assumed defaults, not yet confirmed by the developer

- Settings live in the user's app-data folder.
- Device names: the Companion App reports its model name; Web Client Sessions show browser and address; both can be renamed.
- Properties shows size, modified time, and path.
- UI strings are English, kept in one place.

## Testing Decisions

A good test exercises external behavior through a seam and never reaches into implementation details such as internal types, file layouts of Partials beyond their observable effect, or private helper functions.

Confirmed seams (agreed for M1; the contract is `docs/host-api.md`, whose JSON examples are the fixtures):

1. The Host core's public interface, in-process. A test starts a Host core on an ephemeral port with temporary Shared Folders and a temporary Receive Folder, drives the control face (Start/Stop, Approval, Offers, revoke), and drives the network face with a test client that behaves like the Web Client (HTTP only) or like the Companion App (WebSocket control plus HTTP bytes). This single seam covers Pairing and authentication, Approval, rate-limiting, Sessions, visibility, path safety, Transfers (resume, Partials, naming, integrity, queue), Offers, revocation, and lifecycle behavior such as stopping with active Transfers.
2. The Companion App's Host-protocol client (the Dart layer that speaks Pairing, WebSocket control, and HTTP bytes), tested against a real headless Host core started by the test harness. If the harness proves too costly, fall back in M2 to contract tests against a fake, and record that decision.

Tests assert only what `docs/host-api.md` makes observable: status codes, headers, JSON payloads, bytes on disk, and feed or socket messages.

Behaviors that must be covered at the first seam include: resuming an interrupted transfer in both directions; resuming Device→Host after a Host restart; refusing resume when the source's size or modified time changed; collision auto-rename; illegal-character replacement; refusing path escapes through a link; failing on size mismatch; failing when the source changes mid-Transfer; Approval required and not required; password rate-limiting; revoking a Device; Offers valid until revoked and gone after Host stop; the concurrency limit of 3 with queueing; and the Web Client's zip download.

Not automated in v1: the GPUI window and its drag-and-drop, the Web Client page itself, and Android-specific behavior (foreground service, storage permission flow, mDNS in the field, screen-lock survival). These are covered by the GPUI spike and a manual checklist per milestone.

Prior art: none. The project is greenfield, so the first tests at each seam set the pattern.

## Out of Scope

- Text and clipboard sharing.
- HTTPS/TLS (plain HTTP in v1; revisit later).
- A tray icon or any background operation.
- OS shell integration (right-click "Send to phone" in Windows Explorer).
- Resumable folder zip downloads in the Web Client.
- Hashing and integrity beyond size and modified time.
- Play Store distribution and the folder-grant storage model.
- iOS, macOS, and Linux.
- Access from outside the local network.
- A Web Client that browses the phone's storage (only the Companion App does that).
- An Explorer that browses the whole PC.

## Further Notes

- Domain vocabulary is defined in CONTEXT.md (Host, Device, Companion App, Web Client, Device Storage, Shared Folder, Offer, Receive Folder, Change Permission, Session, Pairing, Approval, Transfer, Folder Transfer, Partial, Explorer, Progress Feed).
- The Host's HTTP/JSON routes, Progress Feed and WebSocket control messages are specified in `docs/host-api.md`.
- Build order: M1 is the Host core plus the Web Client (Shared Folder, password and Approval, QR, download and upload with progress and resume) with the GPUI spike up front. M2 is the Companion App (Pairing, the WebSocket, browsing Device Storage, Transfers over HTTP, mDNS). M3 is Offers, the Change Permission switch, and polish (Properties, drag-and-drop, "Send file…").
- Risks to spike early: GPUI on Windows with pinned dependencies; Android cleartext opt-in, a foreground service with Wi-Fi and wake locks so Transfers survive screen lock, mDNS reliability, and the "All files access" grant flow; the Windows Firewall prompt on first Start.
- ADR candidates not yet written: plain HTTP in v1; the Host as the only server with an outbound Companion App; GPUI instead of Tauri.
