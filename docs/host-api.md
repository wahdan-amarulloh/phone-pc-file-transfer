# Host API contract

The Host's network face for M1–M3: the HTTP/JSON routes the Web Client and the Companion App call, the Host-driven Progress Feed, and the WebSocket control messages the Companion App understands. The control face (the Rust interface the Host window and tests use) is not part of this contract.

Status: current for M1–M3. It is normative: the seam tests in `docs/spec.md` assert the behaviour written here, and the JSON examples double as fixtures. A change a v1 client would misread bumps `PROTOCOL_VERSION` (§2); additive fields and new message types do not. ADR 0004 records why there is one version and why the Web Client's feed is Server-Sent Events.

## 1. Conventions

### Transport

Plain HTTP/1.1 on the local network (ADR 0001); no TLS. JSON bodies are UTF-8 with `Content-Type: application/json; charset=utf-8`. The Host answers unknown JSON fields by ignoring them, and may add fields without notice; clients do the same. Responses carry `Cache-Control: no-store` unless stated otherwise.

No CORS headers: the Web Client is served by the Host, and the Companion App is not a browser. Every route lives under `/api` except the Web Client page at `/`.

There is deliberately no `/v1` path segment. One protocol version (§2) covers the HTTP face, the feed and the WebSocket; a second, path-carried version would drift from it.

### Authentication

A live **Session** is required on every route except `GET /`, `GET /api/host`, the Pairing routes and `POST /api/session`. It is carried by an opaque 256-bit cookie:

```
Set-Cookie: host_session=<token>; Path=/; HttpOnly; SameSite=Lax
```

There is no `Secure` attribute (plain HTTP) and no `Max-Age`: the cookie is a browser-session cookie. The Companion App keeps the cookie in its HTTP client's cookie jar. The Host stores the token server-side and ends it by the rules in §3.

Missing or unknown cookie: **401** with code `session_required`. The page or app shows the Pairing or sign-in screen.

### Errors

Every HTTP error uses one envelope:

```json
{"error": {"code": "outside_root", "message": "That path is outside the Shared Folder."}}
```

`message` is English, suitable to show to a person; `code` is stable and lets a Device translate or branch. Some errors add fields (`bytes`, `retry_after_seconds`, `host_protocol_version`).

| Code | Status | Meaning |
|---|---|---|
| `invalid_request` | 400 | Malformed JSON or a missing required field |
| `invalid_path` | 400 | Bad percent-encoding, a `.` or `..` segment, a backslash, a destination folder that names the Host's own Partial store, or an existing destination component that is a file rather than a folder |
| `session_required` | 401 | No live Session cookie |
| `invalid_credential` | 401 | Wrong password or unknown device token |
| `invalid_pair_token` | 401 | The Pairing Token is expired, used, or unknown |
| `outside_root` | 403 | The path resolves outside the Shared Folder or Receive Folder, including through a link |
| `not_found` | 404 | Unknown id, file, folder, or a revoked Offer |
| `offset_mismatch` | 409 | A PUT started at a different byte count than the Host holds |
| `transfer_not_running` | 409 | A PUT to a queued or paused Transfer |
| `transfer_closed` | 409 | A PUT to a finished, failed or cancelled Transfer |
| `payload_too_large` | 413 | The body exceeds the declared size |
| `range_not_satisfiable` | 416 | The Range starts beyond the end of the file |
| `incompatible_protocol` | 426 | The Companion App's protocol version is not supported |
| `rate_limited` | 429 | Too many failed credential attempts; see `Retry-After` |
| `storage_full` | 507 | The Host or the Device could not write |
| `server_error` | 500 | Unexpected failure |

WebSocket and feed messages reuse these code strings inside their own envelopes (§8, §9).

### Identifiers and timestamps

Ids are opaque, URL-safe random strings, unique per resource: `device_id`, `session_id`, `root_id`, `transfer_id`, `offer_id`, `pairing_request_id`. The `dev_`, `ses_`, `t_`, `off_`, `root_` and `pair_` prefixes in this document mark the kind for a reader only; no client may parse an id, and the Host may mint them without prefixes. The Host mints every id; the one exception is a `transfer_id` the Companion App echoes back from a Host-issued control message (§9).

Times are integer milliseconds since the Unix epoch, field names suffixed `_ms`. Byte counts are integers. The Host preserves a file's modified time to the millisecond where the platform allows; HTTP `Last-Modified` carries only second precision and is a validator, not the source of truth.

### Paths and path safety

Paths are `/`-separated UTF-8 segments, each percent-encoded in URLs. The Host decodes them, canonicalizes the result, and refuses (`403 outside_root`) anything that resolves outside its root, including through symbolic links or junctions. Segments that are empty, `.`, `..`, or contain a backslash or a control character are refused (`400 invalid_path`). The Host never follows a link out of a root, and the Receive Folder paths obey the same rule. A Receive Folder destination that names the Host's own Partial store, or whose existing component is a file rather than a folder, is `400 invalid_path` too (§6.2, §6.3).

On Windows the Host replaces each illegal filename character (`< > : " / \ | ? *` and control characters) with `_`, trims trailing dots and spaces, and avoids reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`). The Web Client and the Companion App see the result as `final_name` and must show that name, never the source name, in a Transfer row.

Listing order is folders first, then case-insensitive name.

## 2. Protocol version and compatibility

One integer, `PROTOCOL_VERSION` in `host-core`, currently **1**. It covers the HTTP routes, the feed payloads and the WebSocket messages together. The Web Client is served by the Host and therefore always matches; it sends no version. The Companion App sends the version in two places:

- `POST /api/pair` and `POST /api/session`, as `protocol_version` (required when `client` is `"companion"`).
- The WebSocket `hello` message (§9).

The rule for v1 is an exact match. On mismatch the Host answers:

- **HTTP 426** with

  ```json
  {"error": {"code": "incompatible_protocol", "message": "This Host uses protocol 1; the Companion App sent 2. Update the Host or the app.", "host_protocol_version": 1, "supported_protocol_versions": [1]}}
  ```

- **WebSocket**, `hello.rejected` and then close code **4001**:

  ```json
  {"type": "hello.rejected", "id": "1", "reason": "incompatible_protocol", "message": "This Host uses protocol 1; the Companion App sent 2. Update the Host or the app.", "host_protocol_version": 1, "supported_protocol_versions": [1]}
  ```

The app shows the message (or its own text keyed on `reason`) and stops; it must not retry. When a v2 exists this section gains a compatibility range; until then v1 fails closed.

## 3. Pairing, Approval, Sessions, revocation and rate limiting

These are the Device-visible rules. Creating and approving a Pairing request, toggling Approval and revoking a Device are control-face actions; only their effects appear here.

### Pairing

**Pairing** is a Device joining for the first time. It happens over `POST /api/pair`.

- The QR code carries the Host URL, plus `?pair_token=<token>` when a password is set. The token is 256-bit random, valid for **2 minutes**, single-use, and replaced when the Host user regenerates the QR.
- With a password set, `POST /api/pair` accepts either the correct `password` or a valid `pair_token`. The token lets the QR path skip typing the password; it is not an alternative to Approval when no password is set (there is no token then).
- With no password and Approval **off**, a new Device is admitted immediately.
- With no password and Approval **on**, the request is held until the Host user approves or denies it in the window. Pending requests expire after **5 minutes**.
- A Web Client Device is named by the Host from the browser and the remote address. A Companion App Device is named from the reported model or `device_name`. Either can be renamed in the Host's Devices list; the client sees the new name after its next Session opens.

### Pairing flows

Web Client:

1. The page opens at `/` (possibly with `?pair_token=…`).
2. `GET /api/session` answers 401 `session_required`; the page shows the join form.
3. `POST /api/pair` with `password` or `pair_token` when needed.
4. Immediate approval returns 200 and `Set-Cookie`. Pending returns 202 with a `pairing_request_id`; the page polls `GET /api/pair/{id}` every `poll_after_ms`.
5. When the Host user approves, the poll returns `status: "approved"` and `Set-Cookie`. A denial or expiry returns the matching status and the page explains it.

Companion App:

1. Scan the QR or enter the address.
2. `GET /api/host` and compare `protocol_version` with the app's; if incompatible, show the same clear update message as §2 before pairing.
3. `POST /api/pair` with `client: "companion"`, `protocol_version`, model and app version, and `password` or `pair_token` when needed.
4. Immediate approval returns 200 with a `device_token` (shown exactly once) and `Set-Cookie`; a pending request polls as above, and the approved poll carries the `device_token` exactly once.
5. The app stores the `device_token` and the Host address. On every later launch, and after a Host restart, it calls `POST /api/session` with the token; no Approval is needed again unless the Device was revoked.

A Device denied or expired may pair again; that is a new request, not a rate-limit failure.

### Approval

Approval exists only when no password is set.

| Password | Approval toggle | New Device |
|---|---|---|
| Set | — | Admitted by the correct password or a valid Pairing Token; no Approval |
| Not set | On | Held until approved or denied on the PC; expires after 5 minutes |
| Not set | Off | Admitted immediately |

The waiting Device sees `status: "pending_approval"` and then `approved`, `denied` or `expired`. Denied and expired are not errors that close the screen; the client offers Pairing again.

### Session lifetime

- One Session per Device at a time. Opening a new Session for the same Device ends the old one with reason `replaced`.
- A Session ends when: the Device calls `DELETE /api/session`; the Host stops; the Host user revokes the Device; or a newer Session replaces it.
- A Companion App losing its WebSocket does **not** end its Session. The Device shows offline, its Transfers pause, and the same cookie resumes on reconnect. This is what lets Transfers survive screen lock and Wi-Fi drops.
- Web Client Sessions end when the Host stops, so a cookie from before a restart is unknown (`401 session_required`).
- The `device_token` is not a Session. It survives Host restarts and is only invalidated by revocation; the Companion App uses it to open a fresh Session.
- Closing the browser drops the Web Client's session cookie. The Device can pair again; with Approval on that means another Approval.

### Revocation

Revoking a Device (Host window) deletes its `device_token` and ends its Session. The Device sees `session.ended` with reason `revoked` on the feed, or the same `session.ended` message followed by WebSocket close code **4004**, then `401 session_required` on HTTP. The app shows that the Host removed access and offers Pairing again; with no password, joining again needs Approval again.

### Rate limiting

Failed credential attempts are counted per source address across `POST /api/pair` and `POST /api/session`: **5 failures within 60 s** trigger a **60 s** block. During the block every credential attempt gets:

```json
{"error": {"code": "rate_limited", "message": "Too many failed attempts. Wait 60 seconds.", "retry_after_seconds": 60}}
```

with `Retry-After: 60`. A success resets the counter. Pairing requests that are merely pending, approved, denied or expired do not count. The Host checks the limit before verifying the credential, so a blocked Device learns nothing about whether its guess was right. Pairing Tokens are counted in the same bucket.

## 4. Routes

Every route the Web Client or the Companion App may call. `HEAD` is supported where noted and never starts a Transfer or returns a body.

| Method | Path | Request | Success | Errors |
|---|---|---|---|---|
| GET | `/` | — | 200, Web Client page | — |
| GET | `/api/host` | — | 200, Host info | — |
| POST | `/api/pair` | Pair request | 200 Pair result, or 202 pending | 400, 401 `invalid_credential`/`invalid_pair_token`, 426, 429 |
| GET | `/api/pair/{pairing_request_id}` | — | 200, Pairing status | 404 |
| POST | `/api/session` | Session request | 200 Session info, `Set-Cookie` | 400, 401, 426, 429 |
| GET | `/api/session` | — | 200, Session info | 401 |
| DELETE | `/api/session` | — | 204 | 401 |
| GET | `/api/roots` | — | 200, Shared Folders | 401 |
| GET | `/api/list/{root_id}?path=` | — | 200, listing | 400, 401, 403, 404 |
| GET, HEAD | `/api/files/{root_id}/{path}` | `Range`, `If-Range` | 200 or 206, bytes | 400, 401, 403, 404, 416 |
| GET | `/api/zip/{root_id}/{path}` | — | 200, streamed zip | 400, 401, 403, 404 |
| GET | `/api/offers` | — | 200, Offers | 401 |
| GET | `/api/offers/{offer_id}` | — | 200, Offer | 401, 404 |
| GET, HEAD | `/api/offers/{offer_id}/content` | `Range`, `If-Range` | 200 or 206, bytes | 401, 404, 416 |
| GET | `/api/receive/resume` | Identity query | 200, resume match | 400, 401, 403 |
| POST | `/api/receive` | Receive request | 200 or 201, Transfer state | 400, 401, 403, 507 |
| GET | `/api/receive/{transfer_id}` | — | 200, Transfer state | 401, 404 |
| PUT | `/api/receive/{transfer_id}` | `X-Transfer-Offset`, bytes | 200, Transfer state | 400, 401, 404, 409, 413, 507 |
| DELETE | `/api/receive/{transfer_id}?reason=` | — | 204 | 400, 401, 404, 409 |
| GET | `/api/transfers` | — | 200, the Session's Transfers | 401 |
| GET | `/api/events` | — | 200, `text/event-stream` | 401 |
| GET | `/api/ws` | WebSocket upgrade | 101 | 401 |

### 4.1 `GET /api/host`

Public. Lets the Companion App check compatibility and choose the join form before pairing.

```json
{"host_name": "Amar-PC", "protocol_version": 1, "password_required": true, "approval_required": false}
```

`approval_required` reports the current toggle, so the page or app can explain what will happen when no password is set.

### 4.2 `POST /api/pair`

```json
{
  "client": "companion",
  "protocol_version": 1,
  "device_name": "Pixel 6a",
  "model": "Pixel 6a",
  "app_version": "0.1.0",
  "password": null,
  "pair_token": null
}
```

`client` is `"web"` or `"companion"`. `protocol_version` is required for `"companion"`. `password` and `pair_token` are alternatives, both optional. A Web Client may omit `device_name`; the Host derives one.

Immediate success (200) sets the cookie and returns:

```json
{"status": "approved", "device": {"device_id": "dev_9f3a", "display_name": "Pixel 6a", "kind": "companion"}, "device_token": "dt_7c21"}
```

`device_token` is present only once, for a newly paired Companion App; it is absent for a Web Client and for re-pairing a Device the Host already knows.

Pending (202):

```json
{"status": "pending_approval", "pairing_request_id": "pair_5b8e", "poll_after_ms": 2000}
```

Errors: 400 `invalid_request`; 401 `invalid_credential` for a wrong password; 401 `invalid_pair_token` for an expired or used token (the client should ask for a new QR); 426 §2; 429 §3.

### 4.3 `GET /api/pair/{pairing_request_id}`

Poll for a pending Pairing request. No Session is needed; the request id is a secret.

```json
{"status": "pending"}
```

```json
{"status": "approved", "device": {"device_id": "dev_9f3a", "display_name": "Pixel 6a", "kind": "companion"}, "device_token": "dt_7c21"}
```

The approved response also sets the Session cookie. `device_token` appears on the first approved poll only. A second poll returns the same `status` without it; a lost token means pairing again. Other statuses are `{"status": "denied"}` and `{"status": "expired"}`. Unknown id: 404 `not_found`.

### 4.4 `POST /api/session`

Opens a Session with a credential the client already holds. This is how the Companion App reconnects after a Host restart, and how a Web Client signs in with the password when it has no cookie.

```json
{"client": "companion", "protocol_version": 1, "device_token": "dt_7c21", "password": null}
```

```json
{"client": "web", "password": "…"}
```

200 with `Set-Cookie` and:

```json
{"session_id": "ses_4a10", "device": {"device_id": "dev_9f3a", "display_name": "Pixel 6a", "kind": "companion"}, "kind": "companion", "host_protocol_version": 1}
```

401 `invalid_credential` for a wrong password or unknown (including revoked) device token; 426 and 429 as in §2–§3.

### 4.5 `GET /api/session`

200 with the same Session object as above. 401 `session_required` when there is no live Session.

### 4.6 `DELETE /api/session`

Ends the Session (the Companion App's "Disconnect", the Web Client's sign-out). Returns 204. The cookie is cleared. The feed closes with `session.ended` reason `left`; a WebSocket closes with 1000.

## 5. Shared Folders

A Device sees only the Shared Folders and the Offers addressed to it.

### 5.1 `GET /api/roots`

```json
{"roots": [{"root_id": "root_1a2b", "name": "Shared"}]}
```

`name` is the folder name the Host user chose. Order is the Host's, stable across Sessions.

### 5.2 `GET /api/list/{root_id}?path=`

`path` is optional and empty for the root. The response echoes the requested path and lists one level:

```json
{"path": "Photos/2026", "entries": [{"name": "Camera", "kind": "folder", "size": null, "modified_ms": 1730450000000}, {"name": "IMG_0001.jpg", "kind": "file", "size": 4123456, "modified_ms": 1730000000000}]}
```

`kind` is `"file"` or `"folder"`. Folders report `size: null`. Illegal or escaping paths: 400 `invalid_path` or 403 `outside_root`; missing folder: 404 `not_found`. An unreadable folder is 403 `outside_root` (it may be a link out of the root).

### 5.3 `GET /api/files/{root_id}/{path}` and `HEAD`

The bytes of one file, with byte-range resume:

- `Accept-Ranges: bytes`, `ETag: "<size>-<modified_ms>"`, `Last-Modified`.
- `Range: bytes=N-` (or `bytes=N-M`) returns **206** with `Content-Range: bytes N-M/size`. One range only; a multi-range request is answered with the whole file and 200.
- `If-Range` with the ETag makes the resume safe: a changed source returns **200** from the start instead of mixing versions.
- A range starting at or beyond the end returns **416** with `Content-Range: bytes */size` and code `range_not_satisfiable`.
- `Content-Disposition: attachment; filename="fallback"; filename*=UTF-8''<percent-encoded name>` so the browser's download manager saves the real name. `Content-Type` is best-effort from the extension, `application/octet-stream` otherwise.
- `HEAD` answers the same headers with no body and does not start a Transfer.

A `GET` (not `HEAD`) starts or continues a Transfer: the starting offset is the requested start, `bytes` counts up as the Host writes the response, and the Transfer is done when the last byte is written. If the connection drops, the Transfer pauses and frees its slot; a later request for the same file and Session continues the same row when the source's size and modified time still match, and starts a new row when they changed. The source changing mid-response fails the Transfer with `source_changed` and aborts the response.

### 5.4 `GET /api/zip/{root_id}/{path}`

The Web Client's folder Transfer: 200 with a streamed `application/zip` of the folder and everything inside it, as one `host_to_device` Transfer whose `size` is `null` (the total is not known up front). It accepts no `Range` and does not resume; a dropped connection fails the Transfer with `reason: "cancelled_by_user"` and the user starts it again. The zip is generated on the fly and not stored. The Web Client only; the Companion App moves folders as Folder Transfers (§10).

## 6. Receive Folder and Device→Host Transfers

Device→Host bytes are sent to `/api/receive`, named for the Receive Folder they land in. The act itself is always a Transfer; the route names the destination, not a direction. Incoming files always land in the Receive Folder, optionally in a subfolder created on demand; Devices do not write into Shared Folders.

### 6.1 Partial matching

A Partial is the unfinished file in the Receive Folder plus its sidecar (Device, source, size, modified time, final name, bytes received). A new request resumes that Partial when all of these match what the sidecar recorded:

- the same Device,
- the same source `name`, and the same `source_path` when the Companion App supplies one (a Web Client supplies none, so its name alone identifies the source),
- the same size,
- the same modified time,
- the same destination folder under the Receive Folder.

The destination folder and `source_path` refine the four fields the spec names: the folder decides where the finished file lands, so two sends of the same file into different folders are different Transfers, and the path tells two same-named files from different phone folders apart. Final names are assigned once and stay with the Partial, so a retry keeps the same collision-renamed name.

A Device→Host Transfer survives a Host restart: the sidecar persists, and the Companion App re-sends with the same identity when it reconnects; the Host answers with the bytes it holds and the PUT continues from there. This is the whole of story 57; the queue itself is not persisted.

### 6.2 `GET /api/receive/resume`

The resume byte query for a Device→Host Transfer. All parameters are optional except `name`, `size` and `modified_ms`:

```
GET /api/receive/resume?name=VID_20261128.mp4&size=123456789&modified_ms=1730000000000&source_path=%2Fstorage%2Femulated%2F0%2FDCIM%2FVID_20261128.mp4&folder=Phone%20backups
```

```json
{"match": {"transfer_id": "t_88ad", "bytes": 52428800, "final_name": "VID_20261128.mp4"}}
```

```json
{"match": null}
```

`folder` is the destination under the Receive Folder; empty or absent means the Receive Folder itself. `source_path` is the Device-side path when the Companion App has one; a Web Client omits it. A `folder` that escapes its root is 403 `outside_root`. A `folder` that names the Host's own Partial store (any spelling, in any depth) or whose existing component is a file rather than a folder is 400 `invalid_path`.

### 6.3 `POST /api/receive`

Opens a Transfer for an incoming file (or resumes one). The Transfer may be Host-initiated (`transfer.send` on the WebSocket, §9) or started by the Companion App; `transfer_id` binds it to a Host-issued Transfer when one exists, and is otherwise absent.

```json
{"name": "VID_20261128.mp4", "size": 123456789, "modified_ms": 1730000000000, "source_path": "/storage/emulated/0/DCIM/VID_20261128.mp4", "folder": "Phone backups/2026", "transfer_id": null}
```

`source_path` is optional; the Companion App sends it, a Web Client omits it.

Fresh Transfer: **201**; resumed Partial: **200**. Both return the Transfer object of §8.1 with two extra fields, `final_folder` and `poll_after_ms`:

```json
{"transfer_id": "t_88ad", "direction": "device_to_host", "name": "VID_20261128.mp4", "final_name": "VID_20261128.mp4", "size": 123456789, "bytes": 52428800, "state": "running", "reason": null, "device_id": "dev_9f3a", "folder_transfer_id": null, "created_ms": 1730200000000, "final_folder": "Phone backups/2026", "poll_after_ms": null}
```

`state` is `running` when a slot is free (the default limit is **3** Transfers, the rest queue in arrival order, first in first out) and `queued` otherwise. A queued response includes `poll_after_ms`; the Companion App may also wait for the Transfer event on the socket. `bytes` is the number of bytes already held, so the Companion App starts sending at that offset. The Host creates a missing destination folder, applies the name rules of §1, and never overwrites an existing file: a collision becomes `name (2).ext` and is reported as `final_name`. The destination folder is refused with 403 `outside_root` when it escapes the Receive Folder, and with 400 `invalid_path` when it names the Host's own Partial store (any spelling Windows folds onto it, at any depth) or an existing component of it is a file rather than a folder.

### 6.4 `PUT /api/receive/{transfer_id}`

Raw bytes, `Content-Type: application/octet-stream`, and the receiver-reports-bytes rule as a header:

```
PUT /api/receive/t_88ad
X-Transfer-Offset: 52428800
<the remaining bytes>
```

The offset must equal the byte count the Host holds, or 409 `offset_mismatch` with the true `bytes` in the body. The Companion App may split a file into several sequential PUTs; each starts at the offset the previous response reported. A PUT to a queued or paused Transfer is 409 `transfer_not_running`; to a finished, failed or cancelled one, 409 `transfer_closed`. Sending more than the declared size is 413 `payload_too_large`. A disk failure is 507 `storage_full`.

A successful PUT returns 200 with the Transfer object of §8.1 plus `final_folder`:

```json
{"transfer_id": "t_88ad", "direction": "device_to_host", "name": "VID_20261128.mp4", "final_name": "VID_20261128.mp4", "size": 123456789, "bytes": 73400320, "state": "running", "reason": null, "device_id": "dev_9f3a", "folder_transfer_id": null, "created_ms": 1730200000000, "final_folder": "Phone backups/2026"}
```

The final PUT, the one that brings `bytes` to `size`, returns `state: "done"`:

```json
{"transfer_id": "t_88ad", "direction": "device_to_host", "name": "VID_20261128.mp4", "final_name": "VID_20261128.mp4", "size": 123456789, "bytes": 123456789, "state": "done", "reason": null, "device_id": "dev_9f3a", "folder_transfer_id": null, "created_ms": 1730200000000, "final_folder": "Phone backups/2026"}
```

When `bytes` reaches `size`, the Partial is renamed to `final_name`, the sidecar is removed, and `state` is `done`. Success requires the count to equal the declared size; a connection that ends early leaves the Partial and the state `paused` (or `failed` for a source change), never `done`.

### 6.5 `GET /api/receive/{transfer_id}`

The held-byte query for a live Transfer: the Transfer object of §8.1 plus `final_folder`.

```json
{"transfer_id": "t_88ad", "direction": "device_to_host", "name": "VID_20261128.mp4", "final_name": "VID_20261128.mp4", "size": 123456789, "bytes": 52428800, "state": "paused", "reason": "device_offline", "device_id": "dev_9f3a", "folder_transfer_id": null, "created_ms": 1730200000000, "final_folder": "Phone backups/2026"}
```

404 once the Transfer has been renamed into place or removed.

### 6.6 `DELETE /api/receive/{transfer_id}`

Cancels and deletes the Partial. `reason` is `cancelled_by_user` (default) or `source_changed`; the latter marks the Transfer failed with `source_changed` so both UIs can explain it. Returns 204. A completed Transfer is 409 `transfer_closed` (cancel does not delete the finished file). This is also how the Web Client's Cancel button stops a Device→Host Transfer while the page is sending; the Host closes the PUT.

## 7. Offers

An Offer is a Host file made available to one Device, served in place. Only the addressed Device sees it. Offers are created and revoked by the Host user; the contract only reads them.

### 7.1 `GET /api/offers`

```json
{"offers": [{"offer_id": "off_2c19", "name": "holiday.mp4", "size": 987654321, "modified_ms": 1729900000000, "created_ms": 1730100000000}]}
```

### 7.2 `GET /api/offers/{offer_id}`

200 with one Offer object as above; 404 `not_found` when the Offer does not belong to this Device, was revoked, or the Host has restarted (Offers are not persisted).

### 7.3 `GET /api/offers/{offer_id}/content` and `HEAD`

The bytes, with the same Range, `If-Range`, ETag, `Last-Modified`, 206/416 and `HEAD` behaviour as §5.3. Resume works until the Offer is revoked or the Host stops; it does not survive a Host restart, because the Offer no longer exists.

An Offer is a `host_to_device` Transfer like any other (name, size, progress, resume). A revoked or stale Offer is 404, not 403, so a Device cannot probe what once existed.

## 8. Transfers and the Progress Feed

A Transfer is one file in one direction; its bytes always move over HTTP, never over a feed or socket. The Progress Feed carries **control only**: state, byte counts and metadata. The Host measures progress at its own HTTP endpoints, so every number on the PC and on the Device comes from the same counter.

### 8.1 The Transfer object

```json
{
  "transfer_id": "t_88ad",
  "direction": "device_to_host",
  "name": "VID_20261128.mp4",
  "final_name": "VID_20261128.mp4",
  "size": 123456789,
  "bytes": 52428800,
  "state": "running",
  "reason": null,
  "device_id": "dev_9f3a",
  "folder_transfer_id": null,
  "created_ms": 1730200000000
}
```

- `direction`: `"device_to_host"` or `"host_to_device"`.
- `state`: `queued`, `running`, `paused`, `failed`, `done`, `cancelled`.
- `reason` on `failed`/`cancelled`: `size_mismatch`, `source_changed`, `name_conflict`, `device_offline`, `permission_denied`, `storage_full`, `host_stopped`, `cancelled_by_user`, or `unsupported`.
- `size` may be `null` for a streamed zip (§5.4), where the total is unknown.
- `folder_transfer_id` groups the per-file Transfers of a Folder Transfer (§10).
- `bytes` never decreases for a given Transfer. A retry that starts over creates a new Transfer.

Only Transfers belonging to the Session are visible: a Web Client sees the ones its Session caused, a Companion App sees the ones to or from its Device. A `running` Transfer holds one of the concurrency slots; a `queued` one waits its turn in arrival order; a `paused` one releases its slot and rejoins the queue head when it resumes, so a pause never blocks another Transfer. `done`, `failed` and `cancelled` hold no slot. A `failed` Transfer keeps its Partial (Device→Host) or its already-received bytes on the Device (`host_to_device`) so Retry can continue it.

`done` and `cancelled` are terminal and leave the list as soon as the final event is sent. `failed` stays until the Device retries or cancels it, so its row and Retry action survive a page reload. A `host_to_device` Transfer that paused because its connection dropped (or its Device went offline) shows `paused` with `reason: "device_offline"` and resumes on the next Range request.

### 8.2 `GET /api/transfers`

200 with the Session's current Transfers:

```json
{"transfers": [{"transfer_id": "t_88ad", "direction": "device_to_host", "name": "VID_20261128.mp4", "final_name": "VID_20261128.mp4", "size": 123456789, "bytes": 52428800, "state": "running", "reason": null, "device_id": "dev_9f3a", "folder_transfer_id": null, "created_ms": 1730200000000}]}
```

### 8.3 `GET /api/events`

The Progress Feed for the Web Client: a Server-Sent Events stream, `Content-Type: text/event-stream`, `Cache-Control: no-store`, one connection per Session. A new connection replaces an old one. The stream starts with `retry: 3000` and a snapshot, then deltas:

```
event: snapshot
data: {"transfers": [...], "offers": [...]}

event: transfer
data: {"transfer": {"transfer_id": "t_88ad", "state": "running", ...}}

event: progress
data: {"transfer_id": "t_88ad", "bytes": 54525952, "size": 123456789}

event: offer.added
data: {"offer": {"offer_id": "off_2c19", "name": "holiday.mp4", ...}}

event: offer.revoked
data: {"offer_id": "off_2c19"}

event: session.ended
data: {"reason": "host_stopped"}
```

- `snapshot` is sent once on connect and contains every current Transfer and Offer for the Session.
- `transfer` is sent on every state change, including the final `done`, `failed` or `cancelled` state.
- `progress` carries byte ticks, coalesced to at most one every 250 ms per Transfer; the last tick always precedes its final `transfer` event.
- `offer.added` and `offer.revoked` keep the Offers list current.
- `session.ended` reasons: `host_stopped`, `revoked`, `replaced`, `left`. The Host then closes the stream. There is no replay by `Last-Event-ID`: the snapshot on reconnect is the recovery path.
- A comment line `: keepalive` every 15 s keeps proxies and phones from dropping the stream.

The Web Client also shows its own send progress in the page; the feed is the Host's view and is the one the PC shows too.

## 9. Companion App control socket

### 9.1 Framing and the handshake

`GET /api/ws` with the Session cookie upgrades to a WebSocket. **Control only:** no file bytes ever travel over this socket; every frame carries metadata (ids, paths, sizes, byte counts, state). Bytes move only in HTTP request and response bodies (§6, §5.3). Frames are UTF-8 JSON text, one message per frame; binary frames are closed with 1003. Max frame 1 MiB. Every message is an object with a `type`. A message that is a reply or a request carries an opaque `id`; the reply echoes it. Messages without `id` are events.

The connection must begin with `hello` within **10 s**:

```json
{"type": "hello", "id": "1", "protocol_version": 1, "app_version": "0.1.0", "device_model": "Pixel 6a", "display_name": "Pixel 6a", "change_permission": false}
```

The Host checks the Session and the version, then answers:

```json
{"type": "hello.ok", "id": "1", "protocol_version": 1, "host_name": "Amar-PC", "device_id": "dev_9f3a", "session_id": "ses_4a10"}
```

Immediately after `hello.ok` the Host sends `transfer.snapshot` with the Device's current Transfers. The app then fetches `GET /api/offers` for its Offers, kept current by `offer.added`/`offer.revoked`. Re-sending `hello` is an error (`invalid_request`) and closes the socket.

`hello.rejected` is sent for a bad version (close 4001) or a dead Session (close 4003, `reason: "session_required"`). Close codes: **4001** incompatible protocol, **4002** handshake timeout, **4003** session required, **4004** session revoked, **4005** session replaced, **4006** idle timeout, **1000** Companion App left, **1001** Host stopping.

Keepalive: the app sends `ping` every 20 s; the Host answers `pong` and closes with 4006 after 60 s without any frame. The Host treats no reply to one of its own requests within **30 s** as a failed operation; a late reply is ignored.

### 9.2 Messages

Every table row is a JSON object with `type` plus the listed fields, and `id` where it is a request or reply.

Client → Host (the Companion App):

| Type | Fields | Meaning |
|---|---|---|
| `hello` | `protocol_version`, `app_version`, `device_model`, `display_name`, `change_permission` | Handshake (above) |
| `ping` | `t` | Keepalive |
| `storage.list.ok` | `path`, `entries` | Listing result: `{name, kind, size, modified_ms}` per entry |
| `storage.mkdir.ok` | `path` | Folder created |
| `storage.rename.ok` | `from`, `to` | Renamed |
| `storage.delete.ok` | `path` | Deleted |
| `transfer.send.done` | `transfer_id` | The app sent every byte the Host received |
| `transfer.send.failed` | `transfer_id`, `reason` | The app could not send (file gone, permission, storage) |
| `transfer.receive.done` | `transfer_id`, `bytes`, `final_path`, `modified_ms` | The file is in Device Storage |
| `transfer.receive.failed` | `transfer_id`, `reason` | The app could not receive or write |
| `transfer.control` | `transfer_id`, `action` | User acted on the phone: `pause`, `resume`, `cancel`, `retry` |
| `change_permission.set` | `enabled` | The switch changed |

Host → Client (to the Companion App):

| Type | Fields | Meaning |
|---|---|---|
| `hello.ok` / `hello.rejected` | above | Handshake result |
| `pong` | `t` | Keepalive reply |
| `storage.list` | `path` | List a Device Storage folder |
| `storage.mkdir` | `path` | Create a folder (always allowed) |
| `storage.rename` | `from`, `to` | Rename (needs Change Permission) |
| `storage.delete` | `path` | Delete (needs Change Permission) |
| `transfer.send` | `transfer_id`, `folder_transfer_id`, `source_path`, `name`, `size`, `modified_ms` | Send this Device file to the Host |
| `transfer.receive` | `transfer_id`, `folder_transfer_id`, `source`, `folder`, `name` | Fetch this Host file into Device Storage; `source` is `{url, name, size, modified_ms}` |
| `transfer.control` | `transfer_id`, `action` | User acted on the PC |
| `transfer.snapshot` | `transfers` | Current Transfers, sent after `hello.ok` |
| `transfer` | `transfer` | A state change, same object as §8.1 |
| `transfer.progress` | `transfer_id`, `bytes`, `size` | Byte ticks, coalesced like the feed |
| `offer.added` / `offer.revoked` | `offer` / `offer_id` | Offers addressed to this Device |
| `session.ended` | `reason` | The Session ended: `host_stopped`, `revoked`, `replaced`; a close follows |
| `server.stopping` | `reason` | The Host is stopping; close follows |

Two examples of a Host request and its reply:

```json
{"type": "storage.list", "id": "7", "path": "/storage/emulated/0/DCIM"}
```

```json
{"type": "storage.list.ok", "id": "7", "path": "/storage/emulated/0/DCIM", "entries": [{"name": "Camera", "kind": "folder", "size": null, "modified_ms": 1730450000000}, {"name": "IMG_0001.jpg", "kind": "file", "size": 4123456, "modified_ms": 1730000000000}]}
```

```json
{"type": "transfer.receive", "id": "12", "transfer_id": "t_88ad", "folder_transfer_id": null, "source": {"url": "/api/files/root_1a2b/Photos/IMG_0001.jpg", "name": "IMG_0001.jpg", "size": 4123456, "modified_ms": 1730000000000}, "folder": "/storage/emulated/0/DCIM/Camera", "name": "IMG_0001.jpg"}
```

Failures of a Host request use the error envelope over the socket:

```json
{"type": "error", "id": "7", "error": {"code": "change_permission_off", "message": "Change Permission is off in the Companion App."}}
```

WS-specific codes beyond §1: `change_permission_off`, `permission_denied`, `storage_full`, `source_changed`, `transfer_unknown`, `unsupported`. `storage.rename` and `storage.delete` while Change Permission is off are rejected by the Device with `change_permission_off`; the Host disables the menu item anyway, but the Device is the authority.

### 9.3 The two byte-moving directions

**device_to_host.** The Host sends `transfer.send` with a `transfer_id`; the app calls `POST /api/receive` with that id and the source identity, then `PUT`s the bytes in one or more requests, following §6.4. Progress comes from the Host reading the PUT bodies. On completion the app sends `transfer.send.done`; on failure it sends `transfer.send.failed` and `DELETE`s the Partial with the right reason. After a Host restart the Transfer id is unknown to the Host; the app re-sends by calling `POST /api/receive` with the same source identity and no id, which resumes the surviving Partial.

**host_to_device.** The Host sends `transfer.receive` only when the Transfer is running. The app fetches `source.url` (relative to the Host base URL) with the Session cookie and `Range`/`If-Range`, so the receiver reports the bytes it already holds. Progress comes from the Host writing the response. The app writes to `folder/name` in Device Storage; if that name exists it overwrites only when Change Permission is on, otherwise it applies the same collision rule and reports the actual name in `transfer.receive.done`. Modified time is set from the message's `modified_ms`; HTTP `Last-Modified` is only a validator. A revoked Offer or missing file fails the Transfer with `not_found`/`unsupported`. After a Host restart the Transfer is gone; the app may retry the URL itself, which starts a new Transfer.

Either side may `pause`, `resume`, `cancel` or `retry` over `transfer.control`; the state changes arrive as `transfer` events to both sides. Pause keeps the bytes moved so far; resume continues from them; cancel deletes the Partial (device_to_host) or stops the response (host_to_device); retry re-queues a failed Transfer with the same id and resumes from the Partial when the identity still matches.

## 10. Folder Transfers

A Folder Transfer is a group of per-file Transfers with a shared `folder_transfer_id`, each independently resumable. The side that starts a folder move enumerates it and creates one Transfer per file:

- A Host→Device folder send: the Host sends one `transfer.receive` per file, each with the same `folder_transfer_id`, once that file is running.
- A Device→Host folder send: the Host sends one `transfer.send` per file with the same group id; each send carries it in `POST /api/receive`.
- The Web Client's folder Transfer is one streamed zip, one Transfer, no group, non-resumable (§5.4).

Combined progress is the sum of the group's `bytes` over the sum of its `size`s; a Transfer in the group failing does not stop the others. There is no separate group endpoint: the group exists only in the `folder_transfer_id` field of the Transfers.

## 11. Not in this contract

- The control face (start/stop, Approval, Offers, settings, revoke, rename, Clear partial files, the Transfers queue) is the Host core's Rust interface, not HTTP.
- The Companion App's discovery and its fallback ladder (M2, #76). The service identity the Host advertises over mDNS is in §13; the QR code contents are described only as URL plus optional `pair_token`.
- The Web Client's static files and JavaScript; only `/` is contracted.
- Device Storage's Android-side permission flow, foreground service, and path rules beyond `storage.*` message shapes.
- Pagination, search and sorting beyond the listing rule in §1; uncompressed folder zips; hashing; thumbnails. These are out of scope in v1.

## 12. Test seams

The two seams in `docs/spec.md` are confirmed as proposed, and this document is the oracle for both.

- **Seam 1, the Host core in-process.** Tests start the Host core on an ephemeral port with temporary Shared Folders and a temporary Receive Folder, drive the control face, and speak this contract as a client: HTTP with a cookie jar for the Web Client, WebSocket plus HTTP for the Companion App. Assertions are on status codes, headers, payloads, bytes on disk, and feed/socket messages — never on internal types or the Partial's file layout.
- **Seam 2, the Companion App's Dart protocol client** against a real headless Host core. Its tests reuse the same fixtures and speak the same messages. If the harness is too costly, the M2 fallback to contract tests against a fake is recorded in the spec's seam 2.

The JSON examples in this document are the fixtures for both seams; a change to one is a contract change and bumps the version when a v1 client would misread it.

## 13. mDNS service identity

While its network face is running, the Host advertises itself over mDNS so the Companion App can find it again (#75 is the Host half; the app's discovery is #76). This section records the identity the app matches on. The advertisement is best-effort: a failure (firewall, no multicast route, name already taken) is logged and reported on the Host's control face, and Start still succeeds — discovery is the app's fallback ladder, not a Host requirement.

- Service type: `_ppft._tcp.local.` (made-up, stable).
- Instance name: the Host's machine name, e.g. `Amar-PC`, unique per Host on the LAN. A conflict is resolved by the mDNS stack (RFC 6762 §9); only the announced instance name changes, never the TXT values.
- SRV port: the port the current `start` bound. A Stop → Start cycle re-advertises the newly bound port (the port-fallback rule from #41 may change it); the Host never advertises a cached port.
- A record: the default adapter selection's IPv4 — the same private-LAN address the Connection screen shows.
- TXT records:
  - `proto=<PROTOCOL_VERSION>` (§2), so the app can refuse a mismatch before making a request;
  - `host=<machine name>`, the same value as the instance name.

`stop` withdraws the advertisement along with the listener, and a second `start` while already running neither rebinds nor re-registers. A loopback-only bind is never advertised: it is not reachable on the LAN.