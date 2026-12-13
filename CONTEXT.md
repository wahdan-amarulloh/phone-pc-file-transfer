# Phone–PC File Transfer

A PC application and an Android phone exchange and browse files over the local network. The PC side decides who may join and shows what is moving.

## Language

**Host**:
The PC-side application. It is the single endpoint every Device joins and the place where access is controlled.
_Avoid_: Server, desktop app, PC app

**Device**:
A phone that has joined the Host and holds a Session.
_Avoid_: Client, peer, remote

**Companion App**:
The Android app a Device runs so that the Host can browse the Device's storage as well as exchange files.
_Avoid_: Android app, mobile app, phone app

**Web Client**:
The page a Device opens in its browser from the Host's URL. It can send and receive files, but its storage cannot be browsed by the Host.
_Avoid_: Web UI, browser app, lite client

**Device Storage**:
The files on a Device that the Host can browse. Only available when the Device runs the Companion App.
_Avoid_: Phone files, remote files

**Shared Folder**:
A folder on the Host, chosen by the Host user, whose contents Devices may see. A Host can have several.
_Avoid_: Share, public folder, root

**Offer**:
A single Host file the Host user makes available to one specific Device through "Send to Device", without placing it in a Shared Folder.
_Avoid_: Push, send link, share

**Receive Folder**:
The Host folder where files sent by a Device land.
_Avoid_: Inbox, upload folder, downloads

**Change Permission**:
The Device owner's switch that lets the Host rename, delete or overwrite existing files in Device Storage. Off by default; adding files and folders is always allowed.
_Avoid_: Write access, edit mode, admin mode

**Settings**:
The Host user's own choices, kept for later launches: the Shared Folders, the Receive Folder, the password, the Transfer limit, the preferred port and adapter, and whether the Host starts on launch.
_Avoid_: Config, preferences, options

**Run State**:
What belongs to the Host's current run and ends when it stops: the Devices, their Sessions, the held Pairing requests, the Pairing Token and the Transfers. Settings outlive it.
_Avoid_: Runtime, live state, cache

**Session**:
A Device's authenticated presence on the Host, lasting until it ends or is revoked.
_Avoid_: Login, connection

**Pairing**:
A Device joining the Host for the first time, by scanning the QR code or opening the URL.
_Avoid_: Connecting, registration

**Pairing Token**:
The single-use, short-lived secret in the QR code that admits a Device when a password is set.
_Avoid_: Pair code, invite, join token

**Device Token**:
The long-lived secret the Companion App stores after its first Pairing, so a later Session needs no Approval.
_Avoid_: API key, auth token

**Approval**:
The Host user's explicit consent to admit a new Device when no password is set.
_Avoid_: Confirmation, permission

**Progress Feed**:
The Host-driven stream of Transfer and Offer state a client follows, carrying no file bytes.
_Avoid_: Event log, updates, notifications

**Transfer**:
One file moving between Host and Device in a single direction, with progress the user can watch.
_Avoid_: Upload, download (the direction depends on whose viewpoint you take)

**Folder Transfer**:
A group of Transfers, one per file in a folder, shown with combined progress.
_Avoid_: Batch, bulk transfer

**Partial**:
The unfinished Host-side copy of a Transfer, kept so the Transfer can resume instead of starting over.
_Avoid_: Temp file, incomplete download

**Explorer**:
The Host's file-browsing view, rooted at the Shared Folders and Receive Folder on the PC side and at Device Storage for the selected Device. The user acts on files through the right-click menu.
_Avoid_: File manager, file browser
