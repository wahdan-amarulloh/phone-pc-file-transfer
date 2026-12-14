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

use host_core::{
    AdapterEnumerator, BindSpec, BoundAddr, ConnectedDevice, DeviceActionError, Host,
    NetworkAdapter, PairingActionError, PairingToken, PeerAddressSource, PendingPairingRequest,
    SystemAdapters, TransferActionError,
};
use tempfile::TempDir;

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
