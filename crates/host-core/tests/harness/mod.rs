//! The seam-1 test harness: a Web-Client-shaped driver for the Host core.
//!
//! A `TestHost` starts the real Host core in-process on a loopback ephemeral
//! port with a temporary Shared Folder, a temporary Receive Folder and a
//! temporary app-data folder (seam 1 in `docs/spec.md`); `start_on` may bind it
//! elsewhere when a test needs that. Its HTTP client keeps a cookie jar across
//! requests, so the same client already behaves like a Web Client and will hold
//! the Host's session cookie once Pairing and Sessions arrive. Later slices
//! configure the folders on the control face and add the `/api` routes; the
//! tests change, the harness stays.
//!
//! Assertions in tests using this harness are on the network face (status
//! codes, headers, bodies) and on the control face's reported bound address —
//! never on the Host's internals.

// One shared module backs several integration-test files, each of which
// exercises a different subset of its helpers; dead-code is expected per file.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::time::Duration;

use host_core::{
    AdapterEnumerator, BindSpec, BoundAddr, ConnectedDevice, DeviceActionError, Host,
    NetworkAdapter, PairingActionError, PairingToken, PeerAddressSource, PendingPairingRequest,
    SystemAdapters, TransferActionError,
};
use tempfile::TempDir;
use tokio::io::AsyncReadExt;

/// The default client's browser User-Agent, so the Host names its Device from
/// the browser family (docs/spec.md, "Device names").
pub const WEB_CLIENT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
     AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
/// The second client's distinct browser User-Agent, so two concurrent Web
/// Client Devices are named differently.
pub const SECOND_WEB_CLIENT_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:133.0) \
     Gecko/20100101 Firefox/133.0";

/// A started-or-stopped Host plus the Web-Client-shaped HTTP client that
/// speaks to it.
pub struct TestHost {
    /// The runtime the Host runs every task on (ADR 0005).
    ///
    /// `Option` so `Drop` can move it out and shut it down without blocking,
    /// which is required because a test drops the harness inside an async
    /// context and `Runtime`'s own blocking `Drop` would panic there.
    runtime: Option<tokio::runtime::Runtime>,
    /// The temporary app-data folder when the harness owns it, so a test that
    /// uses [`TestHost::new`] never touches the real user profile. `None` when
    /// the test supplied the folder and keeps it alive itself. Underscored:
    /// it is never read after construction.
    _app_data: Option<TempDir>,
    /// The app-data folder the Host keeps its settings in, owned or supplied.
    app_data_dir: PathBuf,
    /// The temporary Shared Folder.
    shared_folder: TempDir,
    /// The temporary Receive Folder.
    receive_folder: TempDir,
    host: Host,
    /// The cookie-jar HTTP client, kept for the `TestHost`'s lifetime so the
    /// jar survives across requests and Host restarts.
    client: reqwest::Client,
    /// A second cookie-jar HTTP client with a distinct User-Agent, so a test
    /// can assert two concurrent Devices at the same time (issue #77).
    second_client: reqwest::Client,
    /// The bound address of the running network face, `None` while stopped.
    bound: Option<BoundAddr>,
}

impl TestHost {
    /// Creates a stopped Host with its runtime, its temporary folders and its
    /// cookie-jar HTTP client, using the real OS adapter enumerator.
    pub fn new() -> Self {
        let runtime = build_runtime();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let host = Host::with_app_data(
            runtime.handle().clone(),
            app_data.path(),
            SystemAdapters::new(),
        );
        let app_data_dir = app_data.path().to_path_buf();
        Self::assemble(runtime, host, Some(app_data), app_data_dir)
    }

    /// Creates a stopped Host that keeps its settings in the caller's
    /// `app_data` folder (issue #56's hash round-trip: the same folder is
    /// reused by a later Host while the first one is dropped). The caller owns
    /// the folder and keeps it alive.
    pub fn over_app_data(app_data: impl AsRef<Path>) -> Self {
        let runtime = build_runtime();
        let app_data_dir = app_data.as_ref().to_path_buf();
        let host = Host::with_app_data(
            runtime.handle().clone(),
            &app_data_dir,
            SystemAdapters::new(),
        );
        Self::assemble(runtime, host, None, app_data_dir)
    }

    /// Creates a stopped Host that enumerates adapters through `enumerator`
    /// instead of the real OS interfaces, so adapter selection and URL
    /// composition are tested against a fixed list.
    pub fn with_enumerator<E>(enumerator: E) -> Self
    where
        E: AdapterEnumerator + 'static,
    {
        let runtime = build_runtime();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let host = Host::with_app_data(runtime.handle().clone(), app_data.path(), enumerator);
        let app_data_dir = app_data.path().to_path_buf();
        Self::assemble(runtime, host, Some(app_data), app_data_dir)
    }

    /// Creates a stopped Host whose failed-credential rate limiter keys on the
    /// injected peer-address source instead of the socket's peer IP (issue #57).
    /// A seam-1 test uses this to give its two loopback clients distinct source
    /// addresses, since `127.0.0.2` aliasing is unreliable on Windows.
    pub fn with_peer_address_source<P>(peer_address: P) -> Self
    where
        P: PeerAddressSource + 'static,
    {
        let runtime = build_runtime();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let host = Host::with_peer_address_source(
            runtime.handle().clone(),
            app_data.path(),
            SystemAdapters::new(),
            peer_address,
        );
        let app_data_dir = app_data.path().to_path_buf();
        Self::assemble(runtime, host, Some(app_data), app_data_dir)
    }

    /// The runtime the Host runs on, plus its temporary folders and client.
    fn assemble(
        runtime: tokio::runtime::Runtime,
        host: Host,
        app_data: Option<TempDir>,
        app_data_dir: PathBuf,
    ) -> Self {
        let shared_folder = TempDir::new().expect("the temporary Shared Folder should exist");
        let receive_folder = TempDir::new().expect("the temporary Receive Folder should exist");

        let client = reqwest::Client::builder()
            .cookie_store(true)
            .user_agent(WEB_CLIENT_USER_AGENT)
            .build()
            .expect("the cookie-jar HTTP client should build");
        let second_client = reqwest::Client::builder()
            .cookie_store(true)
            .user_agent(SECOND_WEB_CLIENT_USER_AGENT)
            .build()
            .expect("the second cookie-jar HTTP client should build");

        Self {
            runtime: Some(runtime),
            _app_data: app_data,
            app_data_dir,
            shared_folder,
            receive_folder,
            host,
            client,
            second_client,
            bound: None,
        }
    }

    /// Starts the Host on a loopback ephemeral port and returns its base URL.
    ///
    /// The URL is owned so a test can hold it across later immutable calls
    /// (the cookie-jar client) without staying borrowed through `start`.
    pub async fn start(&mut self) -> String {
        self.start_on(BindSpec::Loopback).await.url()
    }

    /// Starts the Host according to `bind` and returns the bound address.
    pub async fn start_on(&mut self, bind: BindSpec) -> BoundAddr {
        let bound = self.host.start(bind).await.expect("the Host should start");
        self.bound = Some(bound);
        bound
    }

    /// Stops the Host, releasing the port it was bound to.
    pub async fn stop(&mut self) {
        self.host.stop().await;
        self.bound = None;
    }

    /// The bound address of the running network face.
    ///
    /// Panics while the Host is stopped.
    pub fn bound(&self) -> BoundAddr {
        self.bound.expect("the Host is not started")
    }

    /// The base URL of the running network face.
    ///
    /// Panics while the Host is stopped.
    pub fn url(&self) -> String {
        self.bound().url()
    }

    /// The cookie-jar HTTP client, acting as a Web Client.
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// A second cookie-jar HTTP client with a distinct User-Agent, acting as a
    /// second Web Client with its own cookie jar (issue #77).
    pub fn second_client(&self) -> &reqwest::Client {
        &self.second_client
    }

    /// Whether the Host requires Approval for a new Device when no password is
    /// set (issue #77): the control face's Approval toggle.
    pub fn approval_required(&self) -> bool {
        self.host.approval_required()
    }

    /// Sets the Host's password through the control face (issue #56), stored
    /// only as a hash. Setting it gates new joins; it does not end existing
    /// Sessions.
    pub fn set_password(&mut self, password: &str) -> std::io::Result<()> {
        self.host.set_password(password)
    }

    /// Removes the Host's password through the control face (issue #56): the
    /// Approval toggle governs new Devices again.
    pub fn clear_password(&mut self) -> std::io::Result<()> {
        self.host.clear_password()
    }

    /// The app-data folder the Host keeps its settings in (issue #56's
    /// round-trip test reuses one folder across two Hosts).
    pub fn app_data(&self) -> &Path {
        &self.app_data_dir
    }

    /// Sets the Approval toggle through the control face.
    pub fn set_approval_required(&self, required: bool) {
        self.host.set_approval_required(required)
    }

    /// Sets the pending-Pairing expiry in milliseconds (issue #78): a normal
    /// config hook on the control face, used by the Host window and by tests
    /// alike to observe the `expired` state.
    pub fn set_pairing_expiry_ms(&self, ms: u64) {
        self.host.set_pairing_expiry_ms(ms)
    }

    /// Sets the failed-credential rate limit (issue #57): `max_failures` within
    /// `window_ms` trigger a `block_ms` block. A normal config hook on the
    /// control face, used by the Host window and by seam-1 tests alike to
    /// observe the 429 and its expiry quickly.
    pub fn set_rate_limit(&self, max_failures: u32, window_ms: u64, block_ms: u64) {
        self.host.set_rate_limit(max_failures, window_ms, block_ms)
    }

    /// Sets the Progress Feed's coalescing and keepalive intervals in
    /// milliseconds (issue #117). A normal config hook on the control face, used
    /// by seam-1 tests to observe byte ticks and keepalives without waiting out
    /// the real 15 s keepalive.
    pub fn set_feed_timings(&self, progress_ms: u64, keepalive_ms: u64) {
        self.host.set_feed_timings(progress_ms, keepalive_ms)
    }

    /// The current Pairing Token (issue #58): the value it would put in the QR
    /// code and the time it expires, or `None` while no password is set, the
    /// token has expired, or it was spent.
    pub fn pairing_token(&self) -> Option<PairingToken> {
        self.host.pairing_token()
    }

    /// Replaces the Pairing Token through the control face (issue #58): the old
    /// value is invalid immediately. `None` while no password is set.
    pub fn regenerate_pairing_token(&self) -> Option<PairingToken> {
        self.host.regenerate_pairing_token()
    }

    /// Sets how long a Pairing Token stays valid, in milliseconds (issue #58).
    /// The default is 2 minutes (docs/host-api.md §3); a seam-1 test shortens
    /// it to observe `invalid_pair_token` without waiting out the real 2
    /// minutes.
    pub fn set_pairing_token_expiry_ms(&self, ms: u64) {
        self.host.set_pairing_token_expiry_ms(ms)
    }

    /// The pending Pairing requests in arrival order (issue #78), excluding
    /// expired ones.
    pub fn pending_pairing_requests(&self) -> Vec<PendingPairingRequest> {
        self.host.pending_pairing_requests()
    }

    /// Approves a pending Pairing request (issue #78): creates the Device and
    /// its Session, so the next poll sets the cookie.
    pub fn approve_pairing_request(&self, id: &str) -> Result<(), PairingActionError> {
        self.host.approve_pairing_request(id)
    }

    /// Denies a pending Pairing request (issue #78): the client's poll returns
    /// denied and no cookie is ever set.
    pub fn deny_pairing_request(&self, id: &str) -> Result<(), PairingActionError> {
        self.host.deny_pairing_request(id)
    }

    /// The connected Devices (issue #79): those with a live Session, each with
    /// its display name, kind and remote address.
    pub fn connected_devices(&self) -> Vec<ConnectedDevice> {
        self.host.connected_devices()
    }

    /// The current Transfer rows the control face reports (issue #88), in
    /// creation order: one `host_to_device` row per `GET` download.
    pub fn transfers(&self) -> Vec<host_core::TransferRecord> {
        self.host.transfers()
    }

    /// Cancels a running `host_to_device` Transfer by its opaque id through the
    /// control face (issue #119): the in-flight response is aborted at its next
    /// poll, the row becomes `cancelled` with reason `cancelled_by_user` and its
    /// final `transfer` event is published. A `done` or already-`cancelled` row
    /// is a typed `Closed` error, an id with no row is `NotFound`, and neither
    /// ever panics.
    pub fn cancel_transfer(&self, transfer_id: &str) -> Result<(), TransferActionError> {
        self.host.cancel_transfer(transfer_id)
    }

    /// Renames a Device by `device_id` through the control face (issue #79).
    pub fn rename_device(
        &self,
        device_id: &str,
        display_name: &str,
    ) -> Result<(), DeviceActionError> {
        self.host.rename_device(device_id, display_name)
    }

    /// Revokes a Device by `device_id` through the control face (issue #79).
    pub fn revoke_device(&self, device_id: &str) -> Result<(), DeviceActionError> {
        self.host.revoke_device(device_id)
    }

    /// Adds `folder` as a Shared Folder through the real control face
    /// (issue #89), so a seam-1 test arranges its fixtures without writing
    /// `settings.json` itself. The folder is stored as its canonical absolute
    /// path and the network face's live list follows it.
    pub fn add_shared_folder(&mut self, folder: &Path) -> std::io::Result<()> {
        self.host.add_shared_folder(folder)
    }

    /// Removes `folder` from the Shared Folders through the control face
    /// (issue #89); the network face's live list follows it.
    pub fn remove_shared_folder(&mut self, folder: &Path) -> std::io::Result<()> {
        self.host.remove_shared_folder(folder)
    }

    /// The Shared Folders the control face reports, as canonical absolute paths
    /// in the order they were added (issue #89).
    pub fn shared_folders(&self) -> Vec<PathBuf> {
        self.host.shared_folders()
    }

    /// The temporary Shared Folder this Host serves from.
    pub fn shared_folder(&self) -> &Path {
        self.shared_folder.path()
    }

    /// The temporary Receive Folder this Host receives into.
    pub fn receive_folder(&self) -> &Path {
        self.receive_folder.path()
    }

    /// Sets the Receive Folder through the real control face (issue #113), so a
    /// seam-1 test configures the temporary Receive Folder (or reuses one across
    /// a restart) without writing `settings.json` itself. The path is stored as
    /// its canonical absolute path; `None` clears the explicit choice.
    pub fn set_receive_folder(&mut self, folder: Option<&Path>) -> std::io::Result<()> {
        self.host.set_receive_folder(folder)
    }

    /// The Receive Folder the Host will receive into, per the control face: the
    /// explicit choice or, while none is stored, `<first Shared Folder>/Received`
    /// (issue #113). `None` while there is no choice and no Shared Folder.
    pub fn configured_receive_folder(&self) -> Option<PathBuf> {
        self.host.receive_folder()
    }

    /// The local network adapters the Host's control face reports, through
    /// the Host's injected (or real) adapter enumerator.
    pub fn list_adapters(&self) -> std::io::Result<Vec<NetworkAdapter>> {
        self.host.list_adapters()
    }

    /// The composed URL for `adapter` on the running Host's bound port.
    pub fn url_for(&self, adapter: &NetworkAdapter) -> Option<String> {
        self.host.url_for(adapter)
    }

    /// The mDNS advertisement the running Host reports on its control face,
    /// or `None` while stopped (or when the bind is loopback-only).
    pub fn advertisement(&self) -> Option<host_core::Advertisement> {
        self.host.advertisement()
    }
}

impl Drop for TestHost {
    fn drop(&mut self) {
        // A test that forgets `stop` still shuts the server down with the
        // runtime, and the temporary folders are removed by their `TempDir`s.
        // `shutdown_background` is non-blocking, so dropping inside an async
        // test context is safe; `Runtime`'s own blocking `Drop` is not.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

// ---- raw HTTP/1.1 downloads -----------------------------------------------

/// A raw HTTP/1.1 response head, parsed, with the body left unread on the
/// stream so the test controls exactly how much it reads — and when it stops.
pub struct RawResponse {
    pub stream: tokio::net::TcpStream,
    pub status: u16,
    pub content_length: u64,
}

// ---- the Progress Feed reader ----------------------------------------------

/// How long a test waits for one SSE frame before failing.
pub const EVENT_TIMEOUT: Duration = Duration::from_secs(5);

/// One parsed Server-Sent Events block: its `event`, `data`, `retry` or comment
/// line, whichever it carries.
#[derive(Debug, Default)]
pub struct SseFrame {
    pub event: Option<String>,
    pub data: Option<String>,
    pub retry: Option<String>,
    pub comment: Option<String>,
}

impl SseFrame {
    /// The parsed JSON `data` body, panicking when the frame has none.
    pub fn json(&self) -> serde_json::Value {
        let data = self
            .data
            .as_deref()
            .unwrap_or_else(|| panic!("the frame carries data, got: {self:?}"));
        serde_json::from_str(data).unwrap_or_else(|error| panic!("data is JSON: {error}: {data}"))
    }
}

/// A live `GET /api/events` response, parsed one SSE block at a time.
pub struct SseReader {
    response: reqwest::Response,
    buffer: Vec<u8>,
}

impl SseReader {
    /// Opens the Progress Feed with `client`'s cookie jar and returns the
    /// streaming response once its headers arrive.
    pub async fn open(client: &reqwest::Client, url: &str) -> Self {
        let response = client
            .get(format!("{url}/api/events"))
            .send()
            .await
            .expect("GET /api/events reaches the Host");
        Self {
            response,
            buffer: Vec::new(),
        }
    }

    pub fn status(&self) -> reqwest::StatusCode {
        self.response.status()
    }

    pub fn header(&self, name: reqwest::header::HeaderName) -> Option<String> {
        self.response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    }

    /// The next non-empty SSE block, or `None` when the body ends. Comments
    /// (keepalives) are returned like any other block.
    pub async fn next_frame(&mut self) -> Option<SseFrame> {
        loop {
            if let Some(position) = find_blank_line(&self.buffer) {
                let block: Vec<u8> = self.buffer.drain(..position + 2).collect();
                let text = String::from_utf8_lossy(&block[..block.len() - 2]).into_owned();
                if text.trim().is_empty() {
                    continue;
                }
                return Some(parse_frame(&text));
            }
            match self.response.chunk().await {
                Ok(Some(chunk)) => self.buffer.extend_from_slice(&chunk),
                Ok(None) => return None,
                Err(error) => panic!("reading the event stream failed: {error}"),
            }
        }
    }

    /// The next frame, failing if none arrives within [`EVENT_TIMEOUT`].
    pub async fn expect_frame(&mut self) -> SseFrame {
        tokio::time::timeout(EVENT_TIMEOUT, self.next_frame())
            .await
            .expect("an SSE frame should arrive in time")
            .expect("the stream should not end yet")
    }

    /// The next frame named `event`, skipping snapshot, keepalives and other
    /// events.
    pub async fn next_event(&mut self, event: &str) -> SseFrame {
        loop {
            let frame = self.expect_frame().await;
            if frame.event.as_deref() == Some(event) {
                return frame;
            }
        }
    }
}

/// The byte position of the `\n\n` (or `\r\n\r\n`) that ends an SSE block.
fn find_blank_line(buffer: &[u8]) -> Option<usize> {
    buffer.windows(2).position(|window| window == b"\n\n")
}

/// Parses one SSE block's `event`, `data`, `retry` or comment line.
fn parse_frame(block: &str) -> SseFrame {
    let mut frame = SseFrame::default();
    for line in block.split('\n') {
        let line = line.trim_end_matches('\r');
        if let Some(comment) = line.strip_prefix(':') {
            frame.comment = Some(comment.trim().to_string());
        } else if let Some(value) = line.strip_prefix("event:") {
            frame.event = Some(value.trim().to_string());
        } else if let Some(value) = line.strip_prefix("data:") {
            frame.data = Some(value.trim().to_string());
        } else if let Some(value) = line.strip_prefix("retry:") {
            frame.retry = Some(value.trim().to_string());
        }
    }
    frame
}

// ---- the receive helpers ----------------------------------------------------

/// Pairs a Companion App Device through `POST /api/pair` (Approval off) and
/// returns its `device_id` and the one-time `device_token` (docs/host-api.md
/// §4.2). The session cookie lands in the client's jar.
pub async fn pair_companion(host: &TestHost, device_name: &str) -> (String, String) {
    let response = host
        .client()
        .post(format!("{}/api/pair", host.url()))
        .json(&serde_json::json!({
            "client": "companion",
            "protocol_version": 1,
            "device_name": device_name,
            "model": device_name,
        }))
        .send()
        .await
        .expect("POST /api/pair reaches the Host");
    assert_eq!(
        response.status().as_u16(),
        200,
        "the Companion App pairs immediately with Approval off"
    );
    let body: serde_json::Value = response.json().await.expect("the pair body is JSON");
    let device_id = body["device"]["device_id"]
        .as_str()
        .expect("the pair body carries a device_id")
        .to_string();
    let device_token = body["device_token"]
        .as_str()
        .expect("a new Companion Device is minted a device_token")
        .to_string();
    (device_id, device_token)
}

/// Percent-encodes one query value the way the contract's examples spell them
/// (`%20` for a space), so the Host's literal-`+` path rule is respected.
pub fn encode_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The JSON body of `POST /api/receive` (docs/host-api.md §6.3) for the given
/// identity; `source_path` and `folder` are optional.
pub fn receive_body(
    name: &str,
    size: u64,
    modified_ms: u64,
    source_path: Option<&str>,
    folder: Option<&str>,
) -> serde_json::Value {
    let mut body = serde_json::json!({
        "name": name,
        "size": size,
        "modified_ms": modified_ms,
    });
    if let Some(source_path) = source_path {
        body["source_path"] = serde_json::Value::String(source_path.to_string());
    }
    if let Some(folder) = folder {
        body["folder"] = serde_json::Value::String(folder.to_string());
    }
    body
}

/// Sends `POST /api/receive` with the cookie jar's Session.
pub async fn post_receive(host: &TestHost, body: &serde_json::Value) -> (u16, serde_json::Value) {
    post_receive_with(host.client(), &host.url(), body).await
}

/// `POST /api/receive` through a specific cookie jar, so a test can open a
/// receive as a second Device.
pub async fn post_receive_with(
    client: &reqwest::Client,
    url: &str,
    body: &serde_json::Value,
) -> (u16, serde_json::Value) {
    let response = client
        .post(format!("{url}/api/receive"))
        .json(body)
        .send()
        .await
        .expect("POST /api/receive reaches the Host");
    let status = response.status().as_u16();
    let json: serde_json::Value = response.json().await.expect("the receive body is JSON");
    (status, json)
}

/// Sends `GET /api/receive/resume` with the cookie jar's Session.
pub async fn resume_query(
    host: &TestHost,
    name: &str,
    size: u64,
    modified_ms: u64,
    source_path: Option<&str>,
    folder: Option<&str>,
) -> (u16, serde_json::Value) {
    let mut query = format!(
        "name={}&size={size}&modified_ms={modified_ms}",
        encode_component(name)
    );
    if let Some(source_path) = source_path {
        query.push_str(&format!("&source_path={}", encode_component(source_path)));
    }
    if let Some(folder) = folder {
        query.push_str(&format!("&folder={}", encode_component(folder)));
    }
    let response = host
        .client()
        .get(format!("{}/api/receive/resume?{query}", host.url()))
        .send()
        .await
        .expect("GET /api/receive/resume reaches the Host");
    let status = response.status().as_u16();
    let json: serde_json::Value = response.json().await.expect("the resume body is JSON");
    (status, json)
}

/// `PUT /api/receive/{transfer_id}` at the exact offset.
pub async fn put_at(
    host: &TestHost,
    transfer_id: &str,
    offset: u64,
    body: &[u8],
) -> (u16, serde_json::Value) {
    let response = host
        .client()
        .put(format!("{}/api/receive/{transfer_id}", host.url()))
        .header("content-type", "application/octet-stream")
        .header("x-transfer-offset", offset.to_string())
        .body(body.to_vec())
        .send()
        .await
        .expect("PUT /api/receive reaches the Host");
    let status = response.status().as_u16();
    let json: serde_json::Value = response.json().await.expect("the PUT body is JSON");
    (status, json)
}

/// Every regular file under `root`, recursively. Used to observe that a folder
/// holds no new Partial — a filesystem fact, not an internal layout.
pub fn files_under(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return found;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(files_under(&path));
        } else if path.is_file() {
            found.push(path);
        }
    }
    found
}

/// The one file under `root` whose content is exactly `bytes` — a filesystem
/// fact, without naming the Host's internal layout.
pub fn file_holding(root: &Path, bytes: &[u8]) -> Option<PathBuf> {
    files_under(root)
        .into_iter()
        .find(|path| std::fs::read(path).is_ok_and(|content| content == bytes))
}

/// A deterministic payload: `len` bytes, each `seed` advanced by its index, so
/// a misplaced or reordered byte is visible to an exact comparison.
pub fn payload(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|index| seed.wrapping_add(index as u8))
        .collect()
}

// ---- the download fixture (Shared Folder + paired Web Client) --------------

/// A started Host with a Shared Folder, a paired Web Client, the folder's
/// `root_id` and the Session cookie for raw requests.
pub struct Fixture {
    pub host: TestHost,
    pub root: PathBuf,
    pub root_id: String,
    pub session_cookie: String,
}

impl Fixture {
    pub async fn start() -> Self {
        let mut host = TestHost::new();
        let root = host.shared_folder().join("Shared");
        std::fs::create_dir_all(&root).expect("the Shared Folder should be created");
        host.add_shared_folder(&root)
            .expect("adding the Shared Folder should persist");
        host.start().await;
        host.set_approval_required(false);

        let paired = host
            .client()
            .post(format!("{}/api/pair", host.url()))
            .json(&serde_json::json!({ "client": "web" }))
            .send()
            .await
            .expect("POST /api/pair reaches the Host");
        let session_cookie = paired
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .expect("pairing sets the Session cookie")
            .to_string();

        let root_id = {
            let roots = host
                .client()
                .get(format!("{}/api/roots", host.url()))
                .send()
                .await
                .expect("GET /api/roots reaches the Host");
            let body = roots
                .json::<serde_json::Value>()
                .await
                .expect("the roots body is JSON");
            body["roots"]
                .as_array()
                .expect("the roots response carries an array")
                .iter()
                .find(|root| root["name"] == "Shared")
                .unwrap_or_else(|| panic!("the Shared Folder Shared is listed"))["root_id"]
                .as_str()
                .expect("each root carries a root_id")
                .to_string()
        };

        Self {
            host,
            root,
            root_id,
            session_cookie,
        }
    }

    pub fn url(&self) -> String {
        self.host.url()
    }

    /// The paired Web Client's `device_id`, read from the control face.
    pub fn paired_device_id(&self) -> String {
        self.host
            .connected_devices()
            .into_iter()
            .next()
            .expect("the paired Web Client is connected")
            .device_id
    }

    /// Writes `contents` to `name` under the Shared Folder.
    pub fn write(&self, name: &str, contents: &[u8]) -> PathBuf {
        let path = self.root.join(name);
        std::fs::write(&path, contents).expect("the file should be written");
        path
    }

    pub fn file_url(&self, name: &str) -> String {
        format!("{}/api/files/{}/{}", self.host.url(), self.root_id, name)
    }

    /// Sends a raw HTTP/1.1 `GET` carrying the Session cookie, reads the
    /// response head byte by byte (so no body byte is pulled past it), and
    /// returns it with the unread body stream. `Connection: close` makes the
    /// Host close the connection when the body ends, so a full read sees EOF.
    pub async fn raw_get(&self, name: &str, range: Option<&str>) -> RawResponse {
        self.raw(name, "GET", range, Some(&self.session_cookie))
            .await
    }

    /// Sends a raw HTTP/1.1 request with an explicit method, range and
    /// (optional) cookie — the cookie-less and `HEAD` shapes the issue #88
    /// acceptance criteria need — and reads the response head byte by byte.
    pub async fn raw(
        &self,
        name: &str,
        method: &str,
        range: Option<&str>,
        cookie: Option<&str>,
    ) -> RawResponse {
        use tokio::io::AsyncWriteExt;

        let addr = self.host.url().trim_start_matches("http://").to_string();
        let mut stream = tokio::net::TcpStream::connect(&addr)
            .await
            .expect("the Host is listening");
        let cookie_header = match cookie {
            Some(cookie) => format!("Cookie: {cookie}\r\n"),
            None => String::new(),
        };
        let mut request = format!(
            "{method} /api/files/{root_id}/{name} HTTP/1.1\r\n\
             Host: {addr}\r\n{cookie_header}Connection: close\r\n",
            method = method,
            root_id = self.root_id,
            name = name,
            addr = addr,
        );
        if let Some(range) = range {
            request.push_str(&format!("Range: {range}\r\n"));
        }
        request.push_str("\r\n");
        stream
            .write_all(request.as_bytes())
            .await
            .expect("the request is written");

        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0u8; 1];
            stream
                .read_exact(&mut byte)
                .await
                .expect("the response head arrives");
            head.push(byte[0]);
        }
        let head = String::from_utf8(head).expect("the response head is ASCII");
        let status: u16 = head
            .lines()
            .next()
            .unwrap_or("")
            .split(' ')
            .nth(1)
            .unwrap_or("0")
            .parse()
            .expect("the status line carries a status code");
        let content_length = head
            .to_lowercase()
            .split("\r\n")
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(0);

        RawResponse {
            stream,
            status,
            content_length,
        }
    }

    /// Downloads `url` fully through `client`'s cookie jar, returning its bytes.
    pub async fn fetch(&self, client: &reqwest::Client, name: &str) -> Vec<u8> {
        client
            .get(self.file_url(name))
            .send()
            .await
            .expect("the download request reaches the Host")
            .bytes()
            .await
            .expect("the download body arrives")
            .to_vec()
    }

    /// The Transfers listed by `GET /api/transfers` for `client`.
    pub async fn listed_transfers(&self, client: &reqwest::Client) -> Vec<serde_json::Value> {
        let body = client
            .get(format!("{}/api/transfers", self.host.url()))
            .send()
            .await
            .expect("GET /api/transfers reaches the Host")
            .json::<serde_json::Value>()
            .await
            .expect("the transfers body is JSON");
        body["transfers"]
            .as_array()
            .expect("the listing carries a transfers array")
            .clone()
    }
}

/// Creates a directory link at `link` pointing at `target`: a symlink on Unix,
/// a junction on Windows (the platform's real link fixture). The fixture is
/// shared by the list, file and receive suites, so a failed `mklink` fails the
/// test here instead of silently making an escape refusal untestable.
pub fn create_dir_link(link: &Path, target: &Path) {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("the symlink should be created");
    }
    #[cfg(windows)]
    {
        let status = std::process::Command::new("cmd")
            .arg("/C")
            .arg("mklink")
            .arg("/J")
            .arg(link)
            .arg(target)
            .status()
            .expect("mklink /J should run");
        assert!(status.success(), "mklink /J should create the junction");
    }
}

/// The shared runtime builder for both Host constructors.
fn build_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the harness runtime should start")
}
