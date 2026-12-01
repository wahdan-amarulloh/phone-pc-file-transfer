# Web Client (not created yet)

Plain HTML plus a little JavaScript, no build step. The Host serves these files from its own binary. The Web Client talks only to the Host's JSON API, so replacing it later means swapping static files.

Scope for v1:

- Sign in with the password if one is set, and keep the Session cookie.
- Browse the Shared Folders, download files through the browser's own download manager, and resume interrupted downloads.
- Upload files with a progress bar, Cancel, and resume.
- Download a folder as one streamed zip (non-resumable in v1).
- Show Offers addressed to this Device, and Host-driven progress for downloads.

The routes it calls, and the Progress Feed it follows, are in [`docs/host-api.md`](../docs/host-api.md).
