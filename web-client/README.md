# Web Client

Plain HTML plus a little JavaScript, no build step. The Host serves these files from its own binary. The Web Client talks only to the Host's JSON API, so replacing it later means swapping static files.

The design is [`docs/design/web-client.md`](../docs/design/web-client.md), with tokens in [`docs/design/web-client-tokens.json`](../docs/design/web-client-tokens.json).

Scope for v1:

- Sign in with the password if one is set, and keep the Session cookie.
- Browse the Shared Folders, download files through the browser's own download manager, and resume interrupted downloads.
- Upload files with a progress bar, Cancel, and resume.
- Download a folder as one streamed zip (non-resumable in v1).
- Show Offers addressed to this Device, and Host-driven progress for downloads.

The routes it calls, and the Progress Feed it follows, are in [`docs/host-api.md`](../docs/host-api.md).

## Two download paths

A file row offers both, because they have different limits: the row's name is the plain link, and the row's `⋯` action sheet holds "Download" and "Download with resume".

**Browser-manager download (the default, issue #53-a).** The file name is a plain `<a href="/api/files/{root_id}/{path}">`. The browser's download manager owns the bytes, the Cancel button and the retry, and the browser performs its own `Range`/`If-Range` resume against the same Host contract (`docs/host-api.md` §5.3). This is the path for **multi-gigabyte files and background downloads**: keeping the bytes outside the page means they are not limited by the tab's memory and keep moving while the user browses or switches apps.

**Page-tracked, resumable download (issue #121).** The file row's `⋯` action sheet offers "Download with resume", which hands the file to a list the page owns (the sheet's plain "Download" and the row's name link both stay the browser-manager path). The page `fetch`es `/api/files/{root_id}/{path}`, reads `Content-Length`, `ETag`, `Content-Range` and the `Content-Disposition` name, keeps the received chunks, and on interruption re-issues the request with `Range: bytes=<held>-` and `If-Range: <etag>`. A `206` appends, a `200` (the source changed) or `416` restarts from zero, and a finished download is checked against the recorded size before it is saved through an object URL. This is the path that shows its own byte count and Resume in the page.

Its real limits:

- **The bytes live in page memory.** Chunks accumulate in a JavaScript array until the download finishes, so the tracked path is bounded by the phone's available memory and the tab's limits. It is not the path for multi-gigabyte files; use the browser-manager link for those.
- **Plain HTTP on the LAN is not a secure context.** The Host serves plain HTTP (`docs/adr/0001-plain-http-in-v1.md`), so the page cannot use the File System Access API (`showSaveFilePicker`) or OPFS. It saves through a `Blob` and an object URL, which is why the bytes must be held in memory. On HTTPS those APIs would let it stream to disk instead.
- **Nothing is persisted.** The record's metadata and chunks are **not** stored in IndexedDB or anywhere else, so a page reload loses an unfinished tracked download and it must be started again. (The browser-manager path resumes across reloads because the browser persists its own partial file.)
- **No Progress Feed here.** The tracked row counts only the bytes this page holds; the Host's own view of every download this Session moves sits in the Transfers panel under the listing, fed by the Progress Feed (`GET /api/events`, issue #122).

The plain-HTTP and memory notes are why the browser-manager link stays the default and the tracked action is the secondary one.
