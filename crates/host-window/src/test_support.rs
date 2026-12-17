//! The shared GPUI test harness for the Host window (issue #107).
//!
//! TestShell and the helpers around it live here so more than one module can
//! test itself without reaching into another module's `#[cfg(test)] mod tests`:
//! the screens have their own, and the window-level ones are in `shell.rs`.

use super::*;
use crate::screens::password::PASSWORD_SET_PILL;
use gpui_kit::base::Root;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::TestAppContext;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// The shell under test, plus the Host runtime it runs on. The runtime is
/// kept alive for the whole test so the Host's tasks can complete.
pub(crate) struct TestShell {
    pub(crate) window: gpui_kit::AnyWindowHandle,
    pub(crate) shell: Entity<Shell>,
    pub(crate) runtime: Arc<tokio::runtime::Runtime>,
    /// The app-data folder a helper created for the Host's settings, kept
    /// alive for the whole test. `None` when the caller owns it.
    pub(crate) _app_data: Option<TempDir>,
}

/// Opens the shell in a headless 1440 × 900 window, backed by a real Host
/// runtime so Start and Stop do real work.
pub(crate) fn open_shell_window(cx: &mut TestAppContext) -> TestShell {
    let runtime = Arc::new(test_runtime());
    let host: SharedHost = Arc::new(Mutex::new(Host::new(runtime.handle().clone())));
    open_shell_window_for(cx, host, runtime, None)
}

/// Opens the shell around a Host that reports a fixed adapter list, so the
/// Connection screen's default selection and URL composition are
/// deterministic and never touch the real interfaces. The Host's settings
/// live in a fresh temporary app-data folder, so persisted port/adapter
/// state never leaks in from the real user profile (issue #45).
pub(crate) fn open_shell_window_with_adapters(
    cx: &mut TestAppContext,
    adapters: Vec<NetworkAdapter>,
) -> TestShell {
    let runtime = Arc::new(test_runtime());
    let app_data = TempDir::new().expect("the temporary app-data folder should exist");
    let host: SharedHost = Arc::new(Mutex::new(Host::with_app_data(
        runtime.handle().clone(),
        app_data.path(),
        move || Ok(adapters.clone()),
    )));
    open_shell_window_for(cx, host, runtime, Some(app_data))
}

/// Opens the shell around a Host whose settings live in `app_data`, with a
/// fixed adapter list, so the first-Start firewall flag writes to a
/// temporary folder and never touches the real user profile (issue #40).
pub(crate) fn open_shell_window_with_app_data(
    cx: &mut TestAppContext,
    app_data: &Path,
) -> TestShell {
    let adapters = adapters(&[(1, "Ethernet", "192.168.1.5")]);
    open_shell_window_with_app_data_and_adapters(cx, app_data, adapters)
}

/// Opens the shell around a Host whose settings live in `app_data` and that
/// reports `adapters`, so a persistence test can relaunch over the same
/// store and observe the reloaded values (issue #45).
pub(crate) fn open_shell_window_with_app_data_and_adapters(
    cx: &mut TestAppContext,
    app_data: &Path,
    adapters: Vec<NetworkAdapter>,
) -> TestShell {
    let runtime = Arc::new(test_runtime());
    let host: SharedHost = Arc::new(Mutex::new(Host::with_app_data(
        runtime.handle().clone(),
        app_data,
        move || Ok(adapters.clone()),
    )));
    open_shell_window_for(cx, host, runtime, None)
}

/// Opens the shell around a Host whose settings live in `app_data`, and
/// also returns the Host so a test can read the control face the password
/// card drives (issue #60). `app_data` is owned by the caller.
pub(crate) fn open_shell_window_with_password_store(
    cx: &mut TestAppContext,
    app_data: &Path,
) -> (TestShell, SharedHost) {
    let runtime = Arc::new(test_runtime());
    let adapters = adapters(&[(1, "Ethernet", "192.168.1.5")]);
    let host: SharedHost = Arc::new(Mutex::new(Host::with_app_data(
        runtime.handle().clone(),
        app_data,
        move || Ok(adapters.clone()),
    )));
    let shell = open_shell_window_for(cx, Arc::clone(&host), runtime, None);
    (shell, host)
}

/// Opens the shell around a Host with a fixed adapter list in a temporary
/// app-data folder, and also returns the Host so a test can read the
/// control face the observation poll fills (issue #84).
pub(crate) fn open_shell_window_with_host(cx: &mut TestAppContext) -> (TestShell, SharedHost) {
    let runtime = Arc::new(test_runtime());
    let app_data = TempDir::new().expect("the temporary app-data folder should exist");
    let adapters = adapters(&[(1, "Ethernet", "192.168.1.5")]);
    let host: SharedHost = Arc::new(Mutex::new(Host::with_app_data(
        runtime.handle().clone(),
        app_data.path(),
        move || Ok(adapters.clone()),
    )));
    let shell = open_shell_window_for(cx, Arc::clone(&host), runtime, Some(app_data));
    (shell, host)
}

/// Opens the shell around a Host whose settings live in `app_data`, with
/// the given folder picker injected for the Settings screen's "Add
/// folder…" action (issue #81). The Host handle comes back so a test can
/// read the control face the card drives.
pub(crate) fn open_shell_window_with_picker(
    cx: &mut TestAppContext,
    app_data: &Path,
    picker: Box<dyn folder_picker::FolderPicker>,
) -> (TestShell, SharedHost) {
    let runtime = Arc::new(test_runtime());
    let adapters = adapters(&[(1, "Ethernet", "192.168.1.5")]);
    let host: SharedHost = Arc::new(Mutex::new(Host::with_app_data(
        runtime.handle().clone(),
        app_data,
        move || Ok(adapters.clone()),
    )));
    let built = open_shell_window_with(cx, Arc::clone(&host), runtime, None, picker);
    (built, host)
}

/// Reads the Host's Shared Folder list off its own runtime, for a
/// non-async test thread (issue #81).
pub(crate) fn runtime_shared_folders(
    runtime: &tokio::runtime::Runtime,
    host: &SharedHost,
) -> Vec<PathBuf> {
    let host = Arc::clone(host);
    runtime.block_on(async move { host.lock().await.shared_folders() })
}

/// Reads the Host's `password_required` state (what `GET /api/host` reports)
/// off its own runtime, for a non-async test thread (issue #60).
pub(crate) fn password_required(runtime: &tokio::runtime::Runtime, host: &SharedHost) -> bool {
    let host = Arc::clone(host);
    runtime.block_on(async move { host.lock().await.password_required() })
}

/// Reads the Host's `approval_required` state (what `GET /api/host`
/// reports) off its own runtime, for a non-async test thread (issue #84).
pub(crate) fn approval_required(runtime: &tokio::runtime::Runtime, host: &SharedHost) -> bool {
    let host = Arc::clone(host);
    runtime.block_on(async move { host.lock().await.approval_required() })
}

/// Reads `approval_required` the way a Web Client sees it: `GET /api/host`
/// against the running Host (docs/host-api.md §4.1), off its own runtime.
pub(crate) fn http_approval_required(runtime: &tokio::runtime::Runtime, url: &str) -> bool {
    let client = reqwest::Client::builder()
        .build()
        .expect("an HTTP client should build");
    runtime.block_on(async {
        let response = client
            .get(format!("{url}/api/host"))
            .send()
            .await
            .expect("GET /api/host reaches the Host");
        response
            .json::<serde_json::Value>()
            .await
            .expect("the response body is JSON (docs/host-api.md)")
    })["approval_required"]
        .as_bool()
        .expect("GET /api/host reports approval_required (docs/host-api.md §4.1)")
}

/// The Web Client's User-Agent, so the Host names the Pairing request's
/// browser from the browser family (docs/spec.md, "Device names"); copied
/// from the Host core's test harness.
pub(crate) const WEB_CLIENT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
         AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

/// The response of a Web Client `POST /api/pair`: the status, the JSON body
/// and the `Set-Cookie` header, if any (docs/host-api.md §4.2).
pub(crate) struct PairResponse {
    pub(crate) status: u16,
    pub(crate) body: serde_json::Value,
    pub(crate) cookie: Option<String>,
}

/// POSTs a Web Client Pairing request to the running Host, off its own
/// runtime (issue #84).
pub(crate) fn post_pair(runtime: &tokio::runtime::Runtime, url: &str) -> PairResponse {
    let client = reqwest::Client::builder()
        .user_agent(WEB_CLIENT_USER_AGENT)
        .build()
        .expect("a Web-Client-shaped HTTP client should build");
    runtime.block_on(async {
        let response = client
            .post(format!("{url}/api/pair"))
            .json(&serde_json::json!({ "client": "web" }))
            .send()
            .await
            .expect("POST /api/pair reaches the Host");
        let status = response.status().as_u16();
        let cookie = response
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let body = response
            .json::<serde_json::Value>()
            .await
            .expect("the response body is JSON (docs/host-api.md)");
        PairResponse {
            status,
            body,
            cookie,
        }
    })
}

/// Clicks the sidebar's Approval Toggle through its id (issue #84).
pub(crate) fn click_approval_toggle(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("approval-toggle", cx);
    })
    .unwrap();
}

/// Clicks the sidebar's Start/Stop button through its id.
pub(crate) fn click_server_toggle(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("server-toggle", cx);
    })
    .unwrap();
}

/// Lets `rounds` observation polls pass on the GPUI test clock. The
/// observation loop's virtual timer only fires when the test clock moves,
/// so a "never shows up" assertion advances the clock past poll rounds
/// instead of sleeping in real time (issue #84).
pub(crate) async fn past_poll_rounds(cx: &mut TestAppContext, rounds: u32) {
    for _ in 0..rounds {
        cx.executor()
            .timer(OBSERVATION_INTERVAL + Duration::from_millis(50))
            .await;
        cx.run_until_parked();
    }
}

/// A fixed adapter list, in the given (index, name, IPv4) order.
pub(crate) fn adapters(list: &[(u32, &str, &str)]) -> Vec<NetworkAdapter> {
    list.iter()
        .map(|(index, name, ip)| NetworkAdapter {
            index: *index,
            name: (*name).to_string(),
            ipv4: ip.parse().expect("a valid IPv4 literal in the fixture"),
        })
        .collect()
}

/// The single-thread Host runtime the window tests use.
pub(crate) fn test_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(1)
        .build()
        .expect("the test Host runtime should build")
}

/// Opens the shell around `host` on `runtime`, which the returned
/// `TestShell` keeps alive for the whole test.
pub(crate) fn open_shell_window_for(
    cx: &mut TestAppContext,
    host: SharedHost,
    runtime: Arc<tokio::runtime::Runtime>,
    app_data: Option<TempDir>,
) -> TestShell {
    open_shell_window_with(
        cx,
        host,
        runtime,
        app_data,
        folder_picker::default_folder_picker(),
    )
}

/// Like [`open_shell_window_for`] with the folder picker injected, so the
/// Settings screen's "Add folder…" action drives a stub instead of the
/// native dialog (issue #81).
pub(crate) fn open_shell_window_with(
    cx: &mut TestAppContext,
    host: SharedHost,
    runtime: Arc<tokio::runtime::Runtime>,
    app_data: Option<TempDir>,
    folder_picker: Box<dyn folder_picker::FolderPicker>,
) -> TestShell {
    let mut built = None;
    let build = |window: &mut Window, cx: &mut Context<Root>| {
        let shell =
            cx.new(|cx| Shell::with_folder_picker(window, cx, Arc::clone(&host), folder_picker));
        built = Some(shell.clone());
        Root::new(shell, window, cx)
    };
    let window: gpui_kit::AnyWindowHandle = cx
        .open_window(size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)), build)
        .into();
    let shell = built.expect("the window ran its builder");
    TestShell {
        window,
        shell,
        runtime,
        _app_data: app_data,
    }
}

/// Drives the GPUI executor until the server block reports the expected
/// state. The Host work runs on its own runtime threads, so the loop waits
/// in real time rather than only draining the test clock.
pub(crate) fn wait_for_server_state(
    cx: &mut TestAppContext,
    shell: &Entity<Shell>,
    ready: impl Fn(&ServerState) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.run_until_parked();
        if cx.read(|cx| ready(shell.read(cx).server_state())) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the server block never reached the expected state; current: {:?}",
            cx.read(|cx| shell.read(cx).server_state().clone())
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Renders frames until the window satisfies `ready`, so asynchronous
/// updates (the adapter list, a composed URL) can be observed through the
/// UI rather than the entity. The loop advances the test clock, so the
/// observation poll's timers fire between rounds.
pub(crate) fn wait_for_window(
    cx: &mut TestAppContext,
    window: gpui_kit::AnyWindowHandle,
    mut ready: impl FnMut(&mut Window, &mut App) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        cx.executor().advance_clock(Duration::from_millis(50));
        cx.run_until_parked();
        let is_ready = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                ready(window, cx)
            })
            .unwrap();
        if is_ready {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the window never reached the expected state"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Waits until the Connection screen's adapter picker has loaded, so the
/// async control-face read behind it (including the password state) is done.
pub(crate) fn wait_for_connection_loaded(
    cx: &mut TestAppContext,
    window: gpui_kit::AnyWindowHandle,
) {
    wait_for_window(cx, window, |window, _| {
        window
            .try_find("adapter-picker")
            .and_then(|picker| picker.label().map(str::to_string))
            .is_some_and(|label| label.starts_with("Ethernet ("))
    });
}

/// Reads the Host's current Pairing Token (issue #58) off its own runtime,
/// for a non-async test thread (issue #61).
pub(crate) fn runtime_pairing_token(
    runtime: &tokio::runtime::Runtime,
    host: &SharedHost,
) -> host_core::PairingToken {
    let host = Arc::clone(host);
    runtime
        .block_on(async move { host.lock().await.pairing_token() })
        .expect("a set password exposes a Pairing Token")
}

/// Sets a password through the Password card's inline form (a card of the
/// Connection view), which mints a Pairing Token on the control face
/// (issues #60, #58, #61).
pub(crate) fn set_password_through_the_card(
    cx: &mut TestAppContext,
    window: gpui_kit::AnyWindowHandle,
) {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("password-set-action", cx);
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("password-enter-field", cx);
        window.input("correct horse", cx);
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("password-confirm-field", cx);
        window.input("correct horse", cx);
    })
    .unwrap();
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        window.click("password-submit", cx);
    })
    .unwrap();
    wait_for_window(cx, window, |window, _| {
        window
            .try_find("password-status-pill")
            .and_then(|pill| pill.label().map(str::to_string))
            == Some(PASSWORD_SET_PILL.to_string())
    });
}

/// The `POST /api/pair` helper's poll counterpart (docs/host-api.md §4.3):
/// `GET /api/pair/{id}` as the Web Client's page issues it, off the Host's
/// own runtime.
pub(crate) fn poll_pair(
    runtime: &tokio::runtime::Runtime,
    url: &str,
    pairing_request_id: &str,
) -> PairResponse {
    let client = reqwest::Client::builder()
        .build()
        .expect("an HTTP client should build");
    runtime.block_on(async {
        let response = client
            .get(format!("{url}/api/pair/{pairing_request_id}"))
            .send()
            .await
            .expect("GET /api/pair reaches the Host");
        let status = response.status().as_u16();
        let cookie = response
            .headers()
            .get(reqwest::header::SET_COOKIE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let body = response
            .json::<serde_json::Value>()
            .await
            .expect("the response body is JSON (docs/host-api.md)");
        PairResponse {
            status,
            body,
            cookie,
        }
    })
}

/// Reads the control face's connected Devices off the Host's own runtime,
/// for a non-async test thread.
pub(crate) fn connected_devices(
    runtime: &tokio::runtime::Runtime,
    host: &SharedHost,
) -> Vec<String> {
    let host = Arc::clone(host);
    runtime.block_on(async move {
        host.lock()
            .await
            .connected_devices()
            .into_iter()
            .map(|device| device.display_name)
            .collect()
    })
}

/// Turns Approval on or off through the control face, off the Host's own
/// runtime, so a test can pair a Web Client through either path (issue #49).
pub(crate) fn set_approval(runtime: &tokio::runtime::Runtime, host: &SharedHost, required: bool) {
    let host = Arc::clone(host);
    runtime.block_on(async move {
        host.lock().await.set_approval_required(required);
    });
}

/// `GET /api/session` with the `Set-Cookie` value a Pairing returned
/// (docs/host-api.md §4.5), off the Host's own runtime (issue #49): the
/// status and the JSON body.
pub(crate) fn get_session(
    runtime: &tokio::runtime::Runtime,
    url: &str,
    session_cookie: &str,
) -> (u16, serde_json::Value) {
    // A `Set-Cookie` value carries attributes after the first `;`; only the
    // `host_session=…` pair is sent back on the request.
    let cookie = session_cookie
        .split(';')
        .next()
        .unwrap_or(session_cookie)
        .to_string();
    let client = reqwest::Client::builder()
        .build()
        .expect("an HTTP client should build");
    runtime.block_on(async {
        let response = client
            .get(format!("{url}/api/session"))
            .header(reqwest::header::COOKIE, cookie)
            .send()
            .await
            .expect("GET /api/session reaches the Host");
        let status = response.status().as_u16();
        let body = response
            .json::<serde_json::Value>()
            .await
            .expect("the response body is JSON (docs/host-api.md)");
        (status, body)
    })
}

/// A folder on the Host: a fresh temporary directory with a named
/// subfolder, the shape the settings tests need for Shared Folders and
/// Receive Folder picks (issue #82).
pub(crate) fn temp_subfolder(name: &str) -> (TempDir, PathBuf) {
    let base = TempDir::new().expect("the temporary folder root should exist");
    let folder = base.path().join(name);
    std::fs::create_dir(&folder).expect("the folder should be created");
    (base, folder)
}

/// Seeds the store behind `app_data` with one Shared Folder, as a
/// previous launch would have (issue #82).
pub(crate) fn seed_shared_folder(app_data: &Path, folder: &Path) {
    let runtime = test_runtime();
    let mut host = Host::with_app_data(runtime.handle().clone(), app_data, || {
        Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
    });
    host.add_shared_folder(folder)
        .expect("seeding the Shared Folder should persist");
}

/// Reads the Host's Receive Folder off its own runtime, for a non-async
/// test thread (issue #82).
pub(crate) fn runtime_receive_folder(
    runtime: &tokio::runtime::Runtime,
    host: &SharedHost,
) -> Option<PathBuf> {
    let host = Arc::clone(host);
    runtime.block_on(async move { host.lock().await.receive_folder() })
}

/// Seeds the store behind `app_data` with the start-on-launch choice, as a
/// previous launch would have (issue #83).
pub(crate) fn seed_start_on_launch(app_data: &Path, start: bool) {
    let runtime = test_runtime();
    let mut host = Host::with_app_data(runtime.handle().clone(), app_data, || {
        Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
    });
    host.set_start_on_launch(start)
        .expect("seeding the start-on-launch choice should persist");
}

/// Reads the Host's start-on-launch choice off its own runtime, for a
/// non-async test thread (issue #83).
pub(crate) fn runtime_start_on_launch(
    runtime: &tokio::runtime::Runtime,
    host: &SharedHost,
) -> bool {
    let host = Arc::clone(host);
    runtime.block_on(async move { host.lock().await.start_on_launch() })
}

/// Reads the Host's concurrency limit off its own runtime, for a
/// non-async test thread (issue #82).
pub(crate) fn runtime_concurrency(runtime: &tokio::runtime::Runtime, host: &SharedHost) -> u32 {
    let host = Arc::clone(host);
    runtime.block_on(async move { host.lock().await.concurrency() })
}

/// A download in flight over raw TCP (issue #131): the test holds the
/// connection open and reads the body only when it wants the Transfer's byte
/// count to move, because the Host cannot write past a full socket buffer.
/// The `Connection: close` request makes the body end with EOF.
pub(crate) struct InFlightDownload {
    reader: std::io::BufReader<std::net::TcpStream>,
    /// The file's size, from the response's `Content-Length`.
    pub(crate) size: u64,
    /// How many body bytes this side has read so far.
    pub(crate) held: u64,
}

impl InFlightDownload {
    /// Reads up to `bytes` more body bytes, blocking until they arrive (the
    /// socket has a read timeout so a stalled Host fails the test instead of
    /// hanging it), and returns how many arrived.
    pub(crate) fn read_more(&mut self, bytes: usize) -> u64 {
        use std::io::Read as _;

        let mut buf = vec![0u8; bytes];
        let mut read = 0;
        while read < bytes {
            match self.reader.read(&mut buf[read..]) {
                Ok(0) => break,
                Ok(count) => read += count,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => panic!("the in-flight download stays readable: {error}"),
            }
        }
        self.held += read as u64;
        read as u64
    }
}

/// One open window with a real Host serving a temporary Shared Folder that
/// contains a single file, plus a download of that file left in flight so the
/// observation loop has a `running` Transfer row to report (issue #131).
pub(crate) struct InFlightDownloadFixture {
    pub(crate) shell: TestShell,
    pub(crate) host: SharedHost,
    pub(crate) download: InFlightDownload,
    /// Keeps the settings folder alive for the whole test.
    pub(crate) _app_data: TempDir,
    /// Keeps the Shared Folder (and its file) alive for the whole test.
    pub(crate) _shared: TempDir,
}

/// Opens the window around a real Host on an ephemeral port, seeds one
/// `running` `host_to_device` Transfer by downloading `name` through the
/// network face with a Web Client Session, and leaves the response body
/// unread past a small prefix (issue #131). Tests never reach the registry
/// and never write the settings file directly: the Shared Folder is seeded
/// through the control face, and the Transfer arrives through `GET
/// /api/files`.
pub(crate) fn open_shell_with_in_flight_download(
    cx: &mut TestAppContext,
    name: &str,
    contents: &[u8],
) -> InFlightDownloadFixture {
    let app_data = TempDir::new().expect("the temporary app-data folder should exist");
    let (shared_base, shared) = temp_subfolder("Shared");
    std::fs::write(shared.join(name), contents).expect("the Shared Folder file should be written");
    seed_shared_folder(app_data.path(), &shared);

    let (test_shell, host) = open_shell_window_with_password_store(cx, app_data.path());
    let window = test_shell.window;
    let shell = test_shell.shell.clone();
    let runtime = Arc::clone(&test_shell.runtime);
    set_approval(&runtime, &host, false);

    click_server_toggle(cx, window);
    wait_for_server_state(cx, &shell, |state| state.is_running());
    let url = cx.read(|cx| {
        shell
            .read(cx)
            .server_state()
            .url()
            .expect("the running Host reports its URL")
            .to_string()
    });

    let pair = post_pair(&runtime, &url);
    assert_eq!(pair.status, 200, "Approval is off, so the pair is admitted");
    let cookie = pair
        .cookie
        .as_deref()
        .expect("an admitted pair sets a Session cookie")
        .split(';')
        .next()
        .expect("the cookie starts with its name=value pair")
        .to_string();
    let root_id = shared_root_id(&runtime, &url, &cookie, "Shared");

    let mut download = open_download(&url, &root_id, name, &cookie);
    download.read_more(4 * 1024);

    InFlightDownloadFixture {
        shell: test_shell,
        host,
        download,
        _app_data: app_data,
        _shared: shared_base,
    }
}

/// The `root_id` of the named Shared Folder, read from `GET /api/roots` with
/// the Web Client's Session cookie (issue #131).
fn shared_root_id(
    runtime: &tokio::runtime::Runtime,
    url: &str,
    cookie: &str,
    name: &str,
) -> String {
    let client = reqwest::Client::builder()
        .build()
        .expect("an HTTP client should build");
    runtime.block_on(async {
        let response = client
            .get(format!("{url}/api/roots"))
            .header(reqwest::header::COOKIE, cookie)
            .send()
            .await
            .expect("GET /api/roots reaches the Host");
        let body = response
            .json::<serde_json::Value>()
            .await
            .expect("the roots body is JSON (docs/host-api.md)");
        body["roots"]
            .as_array()
            .expect("the roots response carries an array")
            .iter()
            .find(|root| root["name"] == name)
            .unwrap_or_else(|| panic!("the Shared Folder {name:?} is listed"))["root_id"]
            .as_str()
            .expect("each root carries a root_id")
            .to_string()
    })
}

/// Opens a raw `GET` for one Shared Folder file and returns the response with
/// its body unread past the response head (issue #131). The read timeout
/// turns a stalled Host into a test failure rather than a hang.
fn open_download(url: &str, root_id: &str, name: &str, cookie: &str) -> InFlightDownload {
    use std::io::{BufRead as _, Write as _};

    let addr = url.trim_start_matches("http://").to_string();
    let stream = std::net::TcpStream::connect(&addr).expect("the Host is listening");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("the download connection carries a read timeout");
    let mut stream = stream;
    let request = format!(
        "GET /api/files/{root_id}/{name} HTTP/1.1\r\n\
         Host: {addr}\r\nCookie: {cookie}\r\nConnection: close\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .expect("the download request is written");

    let mut reader = std::io::BufReader::new(stream);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .expect("the download response head arrives");
        assert!(
            !line.is_empty(),
            "the response head ends before its blank line"
        );
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let status = head
        .lines()
        .next()
        .unwrap_or("")
        .split(' ')
        .nth(1)
        .unwrap_or("0");
    assert_eq!(status, "200", "a full download answers 200: {head}");
    let size = head
        .to_ascii_lowercase()
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<u64>().ok())
        .expect("the download response reports its Content-Length");

    InFlightDownload {
        reader,
        size,
        held: 0,
    }
}
