//! The Host window: the GPUI shell around the UI-free Host core.
//!
//! `host-core` stays free of any window toolkit (ADR 0003). This crate owns the
//! window, the GPUI executor and the Host's own tokio runtime; the Host starts
//! stopped, and closing the window stops it and quits the process (ADR 0005).
//!
//! The shell follows `docs/design/README.md` and the colors in
//! `docs/design/tokens.json`: a 40 px title bar across the top, a 264 px left
//! sidebar, and the main area beside it. The sidebar carries the server block
//! (status pill, URL, Start/Stop button, security summary with the Approval
//! Toggle), the nav list and the plain-HTTP notice pinned at the bottom.
//! Explorer is the default screen; the Connection nav item switches the main
//! area to the Connection screen (adapter picker, port field and address
//! field) and the Settings nav item to the Settings screen (Shared Folders);
//! Devices stays inert until #49.
//!
//! The shell observes the Host's control face from the background runtime —
//! one poll, one snapshot, one notification path (issue #84): the Approval
//! state and the pending Pairing requests behind the security summary come
//! from that snapshot, which the Devices screen (#49) will extend.

pub mod colors;
pub mod folder_picker;
pub mod qr;
pub mod widgets;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Disableable as _;
use gpui_kit::{
    div, px, rgba, size, AnyElement, App, AppContext as _, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, TaskExt as _, TestSupportExt as _, Window,
    WindowBounds, WindowOptions,
};
use host_core::{
    default_adapter, BindSpec, BoundAddr, Host, NetworkAdapter, PairingToken,
    PendingPairingRequest, DEFAULT_PORT,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use widgets::Tone;

/// The Host and its runtime, shared between boot and the quit handler.
///
/// The Host runs every task on the dedicated multi-thread runtime's handle; the
/// GPUI executor stays separate (ADR 0005).
pub type SharedHost = Arc<Mutex<Host>>;

/// The mono font for URL fields (docs/design/tokens.json, "fonts.mono").
pub const MONO_FONT: &str = "JetBrains Mono";

/// The concise security summary under the Start/Stop button, reflecting the
/// observed Approval state (docs/design/README.md, "Approval dialog"; issue
/// #84): no password is set in this state, so the line carries the Approval
/// on/off value; the password card (issue #60) covers the set case. The `·`
/// separator matches the design's Approval-dialog spec verbatim.
const SECURITY_SUMMARY_ON: &str = "No password · Approval on";
const SECURITY_SUMMARY_OFF: &str = "No password · Approval off";

/// How often the shell polls the Host's control face to fill the observed
/// state (issue #84): short enough that a flip is visible within one human
/// glance, and cheap because each poll reads two in-memory control-face
/// getters under the existing lock.
const OBSERVATION_INTERVAL: Duration = Duration::from_millis(200);

/// The first-Start explanation of the Windows Firewall prompt (issue #40): the
/// user should allow access on Private networks, or a phone on the LAN cannot
/// reach the Host (docs/roadmap.md, manual checklist).
const FIREWALL_EXPLANATION: &str = "Windows may ask to allow the Host through the firewall. Allow access on Private networks so your phone can reach it.";

/// The plain-HTTP notice pinned to the sidebar bottom (ADR 0001).
const PLAIN_HTTP_NOTICE: &str = "Plain HTTP in v1. Traffic on this network is not encrypted.";

/// The window width, in pixels (docs/design/README.md).
pub const WINDOW_WIDTH: f32 = 1440.;

/// The window height, in pixels (docs/design/README.md).
pub const WINDOW_HEIGHT: f32 = 900.;

/// The title bar height, in pixels (docs/design/README.md, "Shell").
pub const TITLE_BAR_HEIGHT: f32 = 40.;

/// The left sidebar width, in pixels (docs/design/README.md, "Shell").
pub const SIDEBAR_WIDTH: f32 = 264.;

/// The port field's maximum length, enough for `65535`.
const PORT_INPUT_MAX_LEN: usize = 5;

/// The concurrency field's maximum length: two digits cover any useful limit
/// and keep an absurd draft from ever reaching the control face.
const CONCURRENCY_INPUT_MAX_LEN: usize = 2;

/// The error shown under the port field when its text is not a valid port.
const PORT_ERROR: &str = "Port must be a number between 1 and 65535.";

/// The helper note under the port field.
const PORT_NOTE: &str = "Applies on the next Start.";

/// The Connection screen's QR card title (docs/design/README.md, "Connection").
const QR_TITLE: &str = "QR code";

/// The caption under the QR: it encodes the bare address when no password is
/// set, or the address plus a Pairing Token when one is (issue #61).
const QR_NOTE: &str = "Scan with a phone camera to open the address.";

/// The single-use expiry note shown beside the QR while a password is set
/// (docs/design/README.md, "Connection": "a QR card with Regenerate and a
/// single-use expiry note"). It states the Pairing Token's rules from
/// docs/host-api.md §3 and what Regenerate does (issue #61).
const QR_EXPIRY_NOTE: &str = "Single-use code. It expires after 2 minutes; Regenerate replaces it.";

/// The Regenerate control's label (docs/design/README.md, "Connection").
const QR_REGENERATE: &str = "Regenerate";

/// The Settings screen's title (docs/design/README.md, "Settings").
const SETTINGS_TITLE: &str = "Settings";

/// The Receive Folder card's section label (docs/design/README.md,
/// "Settings").
const RECEIVE_FOLDER_TITLE: &str = "Receive Folder";

/// The Receive Folder card's unset state: no Shared Folder exists to
/// default from and no choice is stored.
const RECEIVE_FOLDER_UNSET: &str =
    "No Shared Folder yet, so no Receive Folder is set. Add one above.";

/// The action that opens the folder picker for the Receive Folder
/// (docs/design/README.md, "Settings").
const RECEIVE_FOLDER_BROWSE: &str = "Browse…";

/// The Transfers card's section label (docs/design/README.md, "Settings":
/// "concurrency (default 3)" is the card's only control, so the card carries
/// the screen section's name).
const TRANSFERS_TITLE: &str = "Transfers";

/// The helper note under the concurrency field.
const CONCURRENCY_NOTE: &str = "How many Transfers run at once.";

/// The error shown under the concurrency field when its text is not a
/// limit of at least 1.
const CONCURRENCY_ERROR: &str = "The limit must be at least 1.";

/// The Shared Folders card's section label (docs/design/README.md, "Settings").
const SHARED_FOLDERS_TITLE: &str = "Shared Folders";

/// The Shared Folders card's empty state: no Shared Folder exists yet.
const SHARED_FOLDERS_EMPTY: &str =
    "No Shared Folders yet. Devices can only browse folders you add here.";

/// The action that opens the folder picker for a new Shared Folder
/// (docs/design/README.md, "Settings").
const ADD_FOLDER_ACTION: &str = "Add folder…";

/// The action that removes one Shared Folder row (docs/design/README.md,
/// "Settings").
const REMOVE_FOLDER_ACTION: &str = "Remove";

/// The Approval dialog's width, in pixels (docs/design/README.md, "Approval
/// dialog": "Dialog (440 px)").
pub const APPROVAL_DIALOG_WIDTH: f32 = 440.;

/// The Approval dialog's subtitle (docs/design/README.md, "Approval dialog";
/// worded verbatim from the spec, and shared with the password card's unset
/// body in issue #60).
const APPROVAL_SUBTITLE: &str = "No password is set, so you decide who can join.";

/// The Approval dialog's warning InlineBanner message
/// (docs/design/README.md, "Approval dialog").
const APPROVAL_WARNING: &str =
    "Approved Devices can read your Shared Folders and send files to your PC.";

/// The Approve button's label (docs/design/README.md, "Approval dialog").
const APPROVAL_APPROVE: &str = "Approve";

/// The Deny button's label (docs/design/README.md, "Approval dialog").
const APPROVAL_DENY: &str = "Deny";

/// The details box's row labels (docs/design/README.md, "Approval dialog").
const APPROVAL_DETAIL_DEVICE: &str = "Device";
const APPROVAL_DETAIL_APP: &str = "App";
const APPROVAL_DETAIL_ADDRESS: &str = "Address";
const APPROVAL_DETAIL_ASKED: &str = "Asked";

/// How long after `asked_ms` a request still reads as "Just now"
/// (docs/design/README.md, "Approval dialog"): within the last minute the
/// minute-granular clock time would say the same thing with more noise.
const APPROVAL_ASKED_RECENT_MS: u64 = 60_000;

/// The note shown in place of the QR while the Host is stopped.
const QR_UNAVAILABLE: &str = "Start the server to show the QR code.";

/// The Connection screen's password card title (docs/design/README.md,
/// "Connection": settings cards beside the QR card).
const PASSWORD_TITLE: &str = "Password";

/// The password card's status pill while no password is set.
const PASSWORD_UNSET_PILL: &str = "No password";

/// The password card's status pill while a password is set.
const PASSWORD_SET_PILL: &str = "Password set";

/// The password card's body while no password is set. Mirrors the Approval
/// dialog's "No password is set, so you decide who can join."
const PASSWORD_UNSET_BODY: &str = "No password is set, so you decide who can join.";

/// The password card's body while a password is set.
const PASSWORD_SET_BODY: &str = "New Devices must enter the password to join.";

/// The action that opens the inline set-password form.
const PASSWORD_SET_ACTION: &str = "Set password";

/// The action that opens the inline remove confirmation.
const PASSWORD_REMOVE_ACTION: &str = "Remove password";

/// The shared cancel action of both inline flows.
const PASSWORD_CANCEL: &str = "Cancel";

/// The inline set form's new-password field label.
const PASSWORD_ENTER_LABEL: &str = "New password";

/// The inline set form's confirm field label.
const PASSWORD_CONFIRM_LABEL: &str = "Confirm password";

/// The inline set form's submit action.
const PASSWORD_SUBMIT: &str = "Set password";

/// The inline remove confirmation's body: removing the password returns new
/// Devices to the Approval toggle.
const PASSWORD_REMOVE_BODY: &str =
    "Without a password, new Devices follow the Approval toggle again.";

/// The inline remove confirmation's confirm action.
const PASSWORD_REMOVE_CONFIRM: &str = "Remove";

/// The error under the set form when the new password is empty.
const PASSWORD_EMPTY_ERROR: &str = "Enter a password.";

/// The error under the set form when the two fields disagree.
const PASSWORD_MISMATCH_ERROR: &str = "The two passwords do not match.";

/// The error under the set form when the hash could not be persisted.
const PASSWORD_SAVE_ERROR: &str = "The password could not be saved.";

/// The inline flow the password card shows on top of its set/unset state
/// (issue #60). Both flows are small inline panels, so the card needs no modal
/// dependency.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PasswordFlow {
    /// No inline panel; the card shows its current state and one action.
    #[default]
    Idle,
    /// The inline "new password + confirm" form.
    Set,
    /// The inline "remove password?" confirmation.
    Remove,
}

/// Which of the two drafts the set form is editing (issue #60), so one key
/// handler serves both fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PasswordField {
    /// The "New password" field.
    Enter,
    /// The "Confirm password" field.
    Confirm,
}

/// The main-area screen the sidebar nav selects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Screen {
    /// The Explorer placeholder; the default screen.
    #[default]
    Explorer,
    /// The Connection screen (adapter, port and address fields).
    Connection,
    /// The Settings screen (the Shared Folders card; #82/#83 add the rest).
    Settings,
}

/// The server block's state, mirroring the Host's control face.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum ServerState {
    /// The Host is not listening.
    #[default]
    Stopped,
    /// The Host is starting; the button waits for it to report its URL.
    Starting,
    /// The Host is listening at the reported URL.
    Running(String),
    /// The Host is stopping; the button waits for it to return to Stopped.
    Stopping,
}

impl ServerState {
    /// The bound URL, only while the Host is running.
    pub fn url(&self) -> Option<&str> {
        match self {
            ServerState::Running(url) => Some(url),
            _ => None,
        }
    }

    /// Whether the Host is running and listening.
    pub fn is_running(&self) -> bool {
        matches!(self, ServerState::Running(_))
    }
}

/// The URL the sidebar shows for a bound Host.
///
/// The Host binds all interfaces, so its bound IP is `0.0.0.0`, which a phone
/// cannot open. The sidebar shows loopback at the bound port; the Connection
/// screen composes a reachable URL per selected adapter.
fn display_url(bound: &BoundAddr) -> String {
    match bound.ip {
        std::net::IpAddr::V4(ip) if ip.is_unspecified() => {
            format!("http://127.0.0.1:{}", bound.port)
        }
        _ => bound.url(),
    }
}

/// What the window last observed from the Host's control face (issue #84): the
/// Approval state and the pending Pairing requests. One poll on the background
/// runtime fills one snapshot and notifies the entity only when it changes, so
/// the Devices screen (#49) extends this same snapshot with connected Devices
/// instead of adding a second observation mechanism.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ObservedState {
    /// Whether the Host requires Approval for a new Device while no password is
    /// set, as the control face reports it. A fresh Host run starts with
    /// Approval on; the value is in-memory only and survives Stop.
    pub approval_required: bool,
    /// The pending Pairing requests, in the order the control face reports
    /// them (issue #78). Empty while the Host is stopped: `Host::stop` clears
    /// the run's Pairing requests (issue #58).
    pub pending_pairing_requests: Vec<PendingPairingRequest>,
}

/// The Host window's shell: a title bar across the top, the sidebar on the
/// left, and the main area beside it.
pub struct Shell {
    host: SharedHost,
    server: ServerState,
    screen: Screen,
    /// The adapter list from the Host's control face, and the selection the
    /// Connection screen's dropdown shows.
    adapters: Vec<NetworkAdapter>,
    selected_adapter: Option<NetworkAdapter>,
    /// The composed URL for the selected adapter on the running Host, `None`
    /// while stopped (the field then reads "Not running").
    connection_url: Option<String>,
    /// The QR the Connection screen last rendered: the payload and matrix the
    /// card drew, re-encoded from the QR payload (the composed URL plus any
    /// Pairing Token) on every render so it always matches what the card shows.
    /// `None` while stopped. Read by the headless test.
    rendered_qr: Option<qr::QrEncoding>,
    adapter_menu_open: bool,
    /// Whether to show the first-Start Windows Firewall explanation, set on the
    /// first successful Start while the persisted flag was unseen (issue #40).
    firewall_tip_visible: bool,
    /// The preferred port applied on the next Start, plus the field's text.
    preferred_port: u16,
    port_input: String,
    port_error: Option<&'static str>,
    port_focus: FocusHandle,
    /// Whether a password is currently set, read from the control face's
    /// `password_required` (issue #60).
    password_set: bool,
    /// The control-face state the security summary line and the Approval
    /// Toggle show, filled by the observation poll (issue #84).
    observed: ObservedState,
    /// The Pairing Token the QR carries (issue #61), cached from the control
    /// face when the shell loads and on Start, set-password and Regenerate.
    /// `None` while no password is set, after a Stop, or after a password is
    /// removed. The window never expires it itself: a spent or expired token
    /// simply stops admitting host-side until Regenerate mints a fresh one.
    pairing_token: Option<PairingToken>,
    /// The password card's inline flow (set form / remove confirmation).
    password_flow: PasswordFlow,
    /// The set form's two drafts. Cleared on submit or cancel so no plaintext
    /// lingers beyond the input fields (issue #60).
    password_enter: String,
    password_confirm: String,
    /// The set form's validation error, if any.
    password_error: Option<&'static str>,
    password_enter_focus: FocusHandle,
    password_confirm_focus: FocusHandle,
    /// The Shared Folders as the control face reports them, loaded by the
    /// async load and kept in step by the card's actions (issue #81). The
    /// window renders rows from this list; the control face stays the owner.
    shared_folders: Vec<PathBuf>,
    /// The Receive Folder as the control face reports it, loaded by the async
    /// load and kept in step by the card's Browse… action and by every Shared
    /// Folder change (which can change the default, issue #82). `None` renders
    /// the card's unset state; the control face stays the owner.
    receive_folder: Option<PathBuf>,
    /// The concurrency field's text (issue #82); the limit itself lives on the
    /// control face, whose read-back seeds and re-checks the text.
    concurrency_input: String,
    concurrency_error: Option<&'static str>,
    concurrency_focus: FocusHandle,
    /// The folder picker behind the card's "Add folder…" action (issue #80).
    /// The shell owns it so a headless test injects a picker instead of the
    /// native dialog.
    folder_picker: Box<dyn folder_picker::FolderPicker>,
}

impl Shell {
    /// Builds the shell around the given stopped Host and starts loading the
    /// adapter list from the Host's control face, restoring the persisted
    /// preferred port and selected adapter (by IPv4 identity) from the settings
    /// store before falling back to the private-LAN default (issue #45).
    pub fn new(_window: &mut Window, cx: &mut Context<Self>, host: SharedHost) -> Self {
        Self::with_folder_picker(_window, cx, host, folder_picker::default_folder_picker())
    }

    /// Like [`Shell::new`], with the folder picker injected (issue #80): the
    /// production shell uses the native dialog; tests swap in a stub so no real
    /// dialog ever opens. Production callers use [`Shell::new`].
    pub fn with_folder_picker(
        _window: &mut Window,
        cx: &mut Context<Self>,
        host: SharedHost,
        folder_picker: Box<dyn folder_picker::FolderPicker>,
    ) -> Self {
        let loading_host = Arc::clone(&host);
        cx.spawn(async move |this, cx| {
            let loaded = {
                let host = loading_host.lock().await;
                let adapters = host.list_adapters().unwrap_or_default();
                let preferred_port = host
                    .preferred_port()
                    .filter(|port| *port > 0)
                    .unwrap_or(DEFAULT_PORT);
                let selected = host
                    .selected_adapter()
                    .and_then(|ipv4| {
                        adapters
                            .iter()
                            .find(|adapter| adapter.ipv4 == ipv4)
                            .cloned()
                    })
                    .or_else(|| default_adapter(&adapters).map(|selection| selection.adapter));
                let url = selected.as_ref().and_then(|adapter| host.url_for(adapter));
                let password_set = host.password_required();
                // The observed Approval state, seeded here so the security
                // summary never renders a stale default; the poll below keeps
                // the snapshot in step from its first round (issue #84).
                let approval_required = host.approval_required();
                // The Shared Folders load with everything else, so the
                // Settings screen opens on the persisted list (issue #81).
                let shared_folders = host.shared_folders();
                // The Receive Folder and the concurrency limit load with
                // everything else, so the Settings screen opens on the
                // persisted values (issue #82). The port field's own pattern
                // seeds its input text from the loaded value.
                let receive_folder = host.receive_folder();
                let concurrency = host.concurrency();
                // The Pairing Token only exists while a password is set
                // (issue #58); a fresh run starts without one until it is set
                // or regenerated (issue #61).
                let pairing_token = if password_set {
                    host.pairing_token()
                } else {
                    None
                };
                (
                    adapters,
                    selected,
                    preferred_port,
                    url,
                    password_set,
                    pairing_token,
                    approval_required,
                    shared_folders,
                    receive_folder,
                    concurrency,
                )
            };
            let (
                adapters,
                selected,
                preferred_port,
                url,
                password_set,
                pairing_token,
                approval_required,
                shared_folders,
                receive_folder,
                concurrency,
            ) = loaded;
            let _ = this.update(cx, |this, cx| {
                this.adapters = adapters;
                this.selected_adapter = selected;
                if this.server.is_running() {
                    this.connection_url = url;
                }
                this.preferred_port = preferred_port;
                this.port_input = preferred_port.to_string();
                this.password_set = password_set;
                this.observed.approval_required = approval_required;
                this.pairing_token = pairing_token;
                this.shared_folders = shared_folders;
                this.receive_folder = receive_folder;
                this.concurrency_input = concurrency.to_string();
                cx.notify();
            });
        })
        .detach();

        // One poll, one snapshot, one notification path (issue #84): the loop
        // reads the control face under the existing lock every
        // OBSERVATION_INTERVAL and stores the snapshot only when it differs,
        // so the security summary line and the Approval Toggle follow what the
        // Host reports rather than an optimistic guess. It runs whether the
        // Host is running or stopped: while stopped the control face reports
        // the Approval value and an empty pending list.
        let observing_host = Arc::clone(&host);
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(OBSERVATION_INTERVAL).await;
            let observed = {
                let host = observing_host.lock().await;
                ObservedState {
                    approval_required: host.approval_required(),
                    pending_pairing_requests: host.pending_pairing_requests(),
                }
            };
            let alive = this
                .update(cx, |this, cx| {
                    if this.observed != observed {
                        this.observed = observed;
                        cx.notify();
                    }
                    true
                })
                .unwrap_or(false);
            if !alive {
                break;
            }
        })
        .detach();

        Self {
            host,
            server: ServerState::Stopped,
            screen: Screen::Explorer,
            adapters: Vec::new(),
            selected_adapter: None,
            connection_url: None,
            rendered_qr: None,
            adapter_menu_open: false,
            firewall_tip_visible: false,
            preferred_port: DEFAULT_PORT,
            port_input: DEFAULT_PORT.to_string(),
            port_error: None,
            port_focus: cx.focus_handle(),
            password_set: false,
            observed: ObservedState::default(),
            pairing_token: None,
            password_flow: PasswordFlow::Idle,
            password_enter: String::new(),
            password_confirm: String::new(),
            password_error: None,
            password_enter_focus: cx.focus_handle(),
            password_confirm_focus: cx.focus_handle(),
            shared_folders: Vec::new(),
            receive_folder: None,
            concurrency_input: "3".to_string(),
            concurrency_error: None,
            concurrency_focus: cx.focus_handle(),
            folder_picker,
        }
    }

    /// The server block's current state, for tests and later tickets.
    pub fn server_state(&self) -> &ServerState {
        &self.server
    }

    /// The screen the main area currently shows.
    pub fn screen(&self) -> Screen {
        self.screen
    }

    /// The QR code the Connection screen last rendered (a small test seam): its
    /// payload and module matrix, or `None` while the Host is stopped.
    pub fn rendered_qr(&self) -> Option<&qr::QrEncoding> {
        self.rendered_qr.as_ref()
    }

    /// The observed control-face state the security summary line and the
    /// Approval Toggle show (issue #84): the snapshot the observation poll
    /// last read from the control face.
    pub fn observed(&self) -> &ObservedState {
        &self.observed
    }

    /// Whether the Host currently requires Approval, as the observation poll
    /// last read from the control face (issue #84).
    pub fn approval_required(&self) -> bool {
        self.observed.approval_required
    }

    /// The pending Pairing requests the observation poll last read from the
    /// control face (issue #84): empty while the Host is stopped.
    pub fn pending_pairing_requests(&self) -> &[PendingPairingRequest] {
        &self.observed.pending_pairing_requests
    }

    /// The adapter the Connection screen currently selects, once the Host's
    /// adapter list has loaded.
    pub fn selected_adapter(&self) -> Option<&NetworkAdapter> {
        self.selected_adapter.as_ref()
    }

    /// The preferred port applied on the next Start.
    pub fn preferred_port(&self) -> u16 {
        self.preferred_port
    }

    /// The sidebar's Start/Stop button: Start while stopped, Stop while
    /// running, and no-op while a transition is in flight.
    fn toggle_server(&mut self, cx: &mut Context<Self>) {
        match &self.server {
            ServerState::Stopped => self.start_server(cx),
            ServerState::Running(_) => self.stop_server(cx),
            // Starting or Stopping: the button is disabled, and the guard keeps
            // a double press from starting a second transition.
            ServerState::Starting | ServerState::Stopping => {}
        }
    }

    /// Starts the Host on its own runtime and moves to Running when it reports
    /// its bound address.
    ///
    /// The bind uses the preferred port from the Connection screen, so a changed
    /// port applies on the next Start and a running Host is never rebound live.
    /// While the Host is still locked for the start, the selected adapter's URL
    /// is composed through the control face's `url_for`.
    fn start_server(&mut self, cx: &mut Context<Self>) {
        self.server = ServerState::Starting;
        cx.notify();

        let host = Arc::clone(&self.host);
        let selected = self.selected_adapter.clone();
        let preferred_port = self.preferred_port;
        cx.spawn(async move |this, cx| {
            let (started, show_firewall_tip, pairing_token) = {
                let mut host = host.lock().await;
                // Persist the preferred port and the shown adapter (issue #45),
                // best-effort: a failed write must not block Start. The bind
                // starts from the persisted preferred port, then falls back
                // when it is busy; the URL still reports the actually bound
                // port (#41).
                let _ = host.set_preferred_port(Some(preferred_port));
                if let Some(adapter) = &selected {
                    let _ = host.set_selected_adapter(Some(adapter.ipv4));
                }
                // The explanation is informational, never a gate: Start runs
                // first, and only a successful first Start records the flag and
                // asks the window to show the explanation.
                let unseen = !host.firewall_explanation_seen();
                let started = host.start(BindSpec::AllInterfaces { preferred_port }).await;
                let started = started.map(|bound| {
                    let url = selected.as_ref().and_then(|adapter| host.url_for(adapter));
                    (bound, url)
                });
                let show_firewall_tip = unseen && started.is_ok();
                if show_firewall_tip {
                    // Best-effort: a failed write must not undo the Start.
                    let _ = host.set_firewall_explanation_seen(true);
                }
                // While running with a password set, the QR carries a Pairing
                // Token (issue #61). A Start after a fresh launch has none
                // (Stop clears it, #58), so mint one here; a token set while
                // stopped is kept rather than needlessly invalidated.
                let pairing_token = if started.is_ok() && host.password_required() {
                    host.pairing_token()
                        .or_else(|| host.regenerate_pairing_token())
                } else {
                    None
                };
                (started, show_firewall_tip, pairing_token)
            };
            let _ = this.update(cx, |this, cx| {
                this.finish_start(started, show_firewall_tip, pairing_token, cx)
            });
        })
        .detach();
    }

    /// Records the outcome of `Host::start`: the bound address becomes the
    /// sidebar's display URL, or the block returns to Stopped. `show_firewall_tip`
    /// raises the first-Start explanation exactly once (issue #40), and
    /// `pairing_token` is the token the QR carries while running with a password
    /// (issue #61).
    fn finish_start(
        &mut self,
        started: std::io::Result<(BoundAddr, Option<String>)>,
        show_firewall_tip: bool,
        pairing_token: Option<PairingToken>,
        cx: &mut Context<Self>,
    ) {
        self.firewall_tip_visible = show_firewall_tip;
        self.pairing_token = pairing_token;
        self.server = match started {
            Ok((bound, url)) => {
                self.connection_url = url;
                ServerState::Running(display_url(&bound))
            }
            Err(_) => ServerState::Stopped,
        };
        cx.notify();
    }

    /// Stops the Host and returns the server block to Stopped.
    fn stop_server(&mut self, cx: &mut Context<Self>) {
        self.server = ServerState::Stopping;
        self.connection_url = None;
        self.firewall_tip_visible = false;
        // Stop clears the run's Pairing Token host-side (issue #58), so the QR
        // must not keep showing a stale one (issue #61), and the run's pending
        // Pairing requests clear with it (issue #84); the Approval on/off
        // value is not cleared — the control face keeps it in memory across
        // runs.
        self.pairing_token = None;
        self.observed.pending_pairing_requests = Vec::new();
        cx.notify();

        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            host.lock().await.stop().await;
            let _ = this.update(cx, |this, cx| {
                this.server = ServerState::Stopped;
                this.connection_url = None;
                this.pairing_token = None;
                this.observed.pending_pairing_requests = Vec::new();
                cx.notify();
            });
        })
        .detach();
    }

    /// Switches the main area to `screen` (the sidebar nav's action).
    fn show_screen(&mut self, screen: Screen, cx: &mut Context<Self>) {
        if self.screen != screen {
            self.screen = screen;
            cx.notify();
        }
    }

    /// The Shared Folders the Settings card last rendered from (a small test
    /// seam, like `rendered_qr`): the list the async load filled and the card's
    /// actions keep in step with the control face (issue #81).
    pub fn shared_folders(&self) -> &[PathBuf] {
        &self.shared_folders
    }

    /// Runs the injected folder picker (issue #80) and, for a picked folder,
    /// adds it through the control face's `add_shared_folder`. The picker runs
    /// on the UI thread like every other GPUI interaction; only the Host call
    /// crosses to the runtime. A duplicate pick is a control-face no-op
    /// (`add_shared_folder` already refuses to add the same canonical path
    /// twice), and a cancelled pick changes nothing.
    fn pick_and_add_shared_folder(&mut self, cx: &mut Context<Self>) {
        let Some(picked) = self.folder_picker.pick_folder() else {
            return;
        };
        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            let (result, folders, receive_folder) = {
                let mut host = host.lock().await;
                let result = host.add_shared_folder(&picked);
                // Read the list and the Receive Folder back so the cards
                // render what the control face stores, whatever the pick
                // spelled and however the add changed the default (issue #82).
                let folders = host.shared_folders();
                let receive_folder = host.receive_folder();
                (result, folders, receive_folder)
            };
            let _ = this.update(cx, |this, cx| {
                if result.is_ok() {
                    this.shared_folders = folders;
                    this.receive_folder = receive_folder;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Removes one Shared Folder through the control face's
    /// `remove_shared_folder` and re-renders the cards from the list and the
    /// Receive Folder the control face then reports: removing the last folder
    /// drops the Receive Folder's default with it (issue #82). A removal that
    /// races another window is already a no-op there, so the error stays
    /// unactionable.
    fn remove_shared_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            let (folders, receive_folder) = {
                let mut host = host.lock().await;
                let _ = host.remove_shared_folder(&folder);
                let folders = host.shared_folders();
                let receive_folder = host.receive_folder();
                (folders, receive_folder)
            };
            let _ = this.update(cx, |this, cx| {
                this.shared_folders = folders;
                this.receive_folder = receive_folder;
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens or closes the Connection screen's adapter picker.
    fn toggle_adapter_menu(&mut self, cx: &mut Context<Self>) {
        self.adapter_menu_open = !self.adapter_menu_open;
        cx.notify();
    }

    /// Runs the injected folder picker (issue #80) and, for a picked folder,
    /// sets the Receive Folder through the control face's
    /// `set_receive_folder(Some)` and re-renders the field from the value the
    /// control face stores. A cancelled pick changes nothing.
    fn pick_and_set_receive_folder(&mut self, cx: &mut Context<Self>) {
        let Some(picked) = self.folder_picker.pick_folder() else {
            return;
        };
        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            let folder = {
                let mut host = host.lock().await;
                // Best-effort: a failed write keeps the previous value; the
                // read-back below shows whatever the control face stores.
                let _ = host.set_receive_folder(Some(&picked));
                host.receive_folder()
            };
            let _ = this.update(cx, |this, cx| {
                this.receive_folder = folder;
                cx.notify();
            });
        })
        .detach();
    }

    /// Applies the concurrency field's text to the limit when it is at least
    /// 1, persisting it through the control face's `set_concurrency`; a
    /// smaller draft keeps the last valid limit and shows the error, so a
    /// value below 1 never reaches the control face (which refuses zero).
    fn apply_concurrency_input(&mut self, cx: &mut Context<Self>) {
        match self.concurrency_input.parse::<u32>() {
            Ok(limit) if limit >= 1 => {
                self.concurrency_error = None;
                let host = Arc::clone(&self.host);
                cx.spawn(async move |this, cx| {
                    let persisted = {
                        let mut host = host.lock().await;
                        // Best-effort: a failed write keeps the previous value;
                        // the read-back below shows whatever the control face
                        // stores.
                        let _ = host.set_concurrency(limit);
                        host.concurrency()
                    };
                    let _ = this.update(cx, |this, cx| {
                        this.concurrency_input = persisted.to_string();
                        cx.notify();
                    });
                })
                .detach();
            }
            _ => self.concurrency_error = Some(CONCURRENCY_ERROR),
        }
        cx.notify();
    }

    /// Selects an adapter in the picker. Changing the selection only recomposes
    /// the URL for the running Host; the bind never changes. The selection is
    /// persisted by the adapter's IPv4 identity so a relaunch re-selects it
    /// even if the adapter order changed (issue #45). `url_for` runs on the
    /// control face while the Host is locked.
    fn select_adapter(&mut self, adapter: NetworkAdapter, cx: &mut Context<Self>) {
        self.selected_adapter = Some(adapter.clone());
        self.adapter_menu_open = false;
        if !self.server.is_running() {
            self.connection_url = None;
        }
        let host = Arc::clone(&self.host);
        let ipv4 = adapter.ipv4;
        cx.spawn(async move |this, cx| {
            let mut host = host.lock().await;
            // Best-effort: the selection persists; a failed write must not undo
            // the in-memory selection or the composed URL.
            let _ = host.set_selected_adapter(Some(ipv4));
            let url = host.url_for(&adapter);
            let _ = this.update(cx, |this, cx| {
                this.connection_url = url;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Applies the port field's text to the preferred port when it is a valid
    /// port; an invalid draft keeps the last valid port and shows the error.
    fn apply_port_input(&mut self) {
        match self.port_input.parse::<u16>() {
            Ok(port) if port > 0 => {
                self.preferred_port = port;
                self.port_error = None;
            }
            _ => self.port_error = Some(PORT_ERROR),
        }
    }

    /// The Connection screen's address text: the selected adapter's URL on the
    /// running Host, or "Not running" while stopped.
    fn connection_address(&self) -> String {
        match &self.connection_url {
            Some(url) => url.clone(),
            None if self.server.is_running() => "No adapter".to_string(),
            None => "Not running".to_string(),
        }
    }

    /// The text the QR encodes (issue #61): the composed URL plus the cached
    /// Pairing Token (`?pair_token=…`) while a password is set, and the bare URL
    /// otherwise (docs/host-api.md §3). The token is whatever the control face
    /// last reported; the window does not re-read or expire it at render, so a
    /// spent or expired token keeps showing until Regenerate replaces it.
    /// `None` while stopped, when there is no URL to encode.
    fn qr_payload(&self) -> Option<String> {
        let url = self.connection_url.as_deref()?;
        match &self.pairing_token {
            Some(token) if self.password_set => Some(format!("{url}?pair_token={}", token.token)),
            _ => Some(url.to_string()),
        }
    }

    /// Replaces the QR's Pairing Token through the control face's
    /// `regenerate_pairing_token` (issue #58), which invalidates the previous
    /// value host-side immediately, and re-renders the QR with the new one
    /// (issue #61). The old scan stops working; the fresh scan joins.
    fn regenerate_qr_token(&mut self, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            let token = {
                let host = host.lock().await;
                host.regenerate_pairing_token()
            };
            let _ = this.update(cx, |this, cx| {
                this.pairing_token = token;
                cx.notify();
            });
        })
        .detach();
    }

    /// Opens the inline set-password form, clearing any prior drafts so a
    /// reopened form never echoes a prior plaintext (issue #60).
    fn open_password_form(&mut self, cx: &mut Context<Self>) {
        self.password_flow = PasswordFlow::Set;
        self.password_enter.clear();
        self.password_confirm.clear();
        self.password_error = None;
        cx.notify();
    }

    /// Opens the inline remove-password confirmation.
    fn open_password_remove(&mut self, cx: &mut Context<Self>) {
        self.password_flow = PasswordFlow::Remove;
        self.password_error = None;
        cx.notify();
    }

    /// Closes either inline flow and clears the set form's drafts.
    fn cancel_password_flow(&mut self, cx: &mut Context<Self>) {
        self.password_flow = PasswordFlow::Idle;
        self.password_enter.clear();
        self.password_confirm.clear();
        self.password_error = None;
        cx.notify();
    }

    /// Applies one keystroke to the set form's `field`, clearing any stale
    /// validation error. Backspace drops the last character; any other
    /// character with a `key_char` appends it.
    fn handle_password_key(&mut self, field: PasswordField, event: &KeyDownEvent) {
        let target = match field {
            PasswordField::Enter => &mut self.password_enter,
            PasswordField::Confirm => &mut self.password_confirm,
        };
        if event.keystroke.key.as_str() == "backspace" {
            target.pop();
        } else if let Some(character) = event.keystroke.key_char.as_ref() {
            target.push_str(character);
        }
        self.password_error = None;
    }

    /// Validates the set form's drafts and, on a match, hashes and persists the
    /// password through the control face's `set_password` (issue #56). The
    /// plaintext leaves the input fields only for that synchronous
    /// hashing-and-persist call; the drafts are cleared before the await, so no
    /// copy lingers in a field once the call returns.
    fn submit_password(&mut self, cx: &mut Context<Self>) {
        if self.password_enter.is_empty() {
            self.password_error = Some(PASSWORD_EMPTY_ERROR);
            cx.notify();
            return;
        }
        if self.password_enter != self.password_confirm {
            self.password_error = Some(PASSWORD_MISMATCH_ERROR);
            cx.notify();
            return;
        }
        // The plaintext leaves the input fields here, passed by value into the
        // Host task; the drafts are cleared so the fields show nothing on
        // return.
        let host = Arc::clone(&self.host);
        let password = std::mem::take(&mut self.password_enter);
        self.password_confirm.clear();
        self.password_error = None;
        cx.spawn(async move |this, cx| {
            let (result, pairing_token) = {
                let mut host = host.lock().await;
                let result = host.set_password(&password);
                // Setting a password mints a fresh Pairing Token on the control
                // face (issue #58); read it back so the QR shows it at once
                // (issue #61).
                let pairing_token = result.as_ref().ok().and_then(|_| host.pairing_token());
                (result, pairing_token)
            };
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.password_set = true;
                        this.pairing_token = pairing_token;
                        this.password_flow = PasswordFlow::Idle;
                        this.password_enter.clear();
                        this.password_confirm.clear();
                        this.password_error = None;
                    }
                    Err(_) => {
                        this.password_flow = PasswordFlow::Set;
                        this.password_error = Some(PASSWORD_SAVE_ERROR);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Removes the password through the control face's `clear_password`
    /// (issue #56), flipping the card back to its unset state.
    fn confirm_remove_password(&mut self, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            let result = {
                let mut host = host.lock().await;
                host.clear_password()
            };
            let _ = this.update(cx, |this, cx| {
                if result.is_ok() {
                    this.password_set = false;
                    // Removing the password discards the Pairing Token host-side
                    // (issue #58), so the QR must not keep carrying one (issue
                    // #61).
                    this.pairing_token = None;
                    this.password_flow = PasswordFlow::Idle;
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Flips the Approval requirement through the control face's
    /// `set_approval_required` (issue #84). Deliberately no optimistic flip:
    /// the security summary line and the Toggle follow on the next observation
    /// round-trip, which keeps a single notification path for the observed
    /// state. In-memory only; persisting the toggle arrives with #7's store.
    fn toggle_approval(&mut self, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.host);
        let required = !self.observed.approval_required;
        cx.spawn(async move |_this, _cx| {
            host.lock().await.set_approval_required(required);
        })
        .detach();
    }

    /// Approves the pending Pairing request with `pairing_request_id` through
    /// the control face (issue #85): the Device gains its Session, and the next
    /// observation round drops the request from the pending list, which
    /// dismisses the dialog. Deliberately no optimistic removal: the dialog
    /// follows the control face, so a request resolved elsewhere behaves
    /// exactly like one resolved here. A resolution that races another window
    /// or the expiry is already resolved then, and the dialog dismisses
    /// through the observation just the same, so the error stays unactionable.
    fn approve_pairing(&mut self, pairing_request_id: String, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.host);
        cx.spawn(async move |_this, _cx| {
            let _ = host
                .lock()
                .await
                .approve_pairing_request(&pairing_request_id);
        })
        .detach();
    }

    /// Denies the pending Pairing request with `pairing_request_id` through the
    /// control face (issue #85): no cookie is ever set, and the next
    /// observation round drops the request from the pending list. A resolution
    /// that races another window or the expiry is already resolved then, and
    /// the dialog dismisses through the observation just the same, so the
    /// error stays unactionable.
    fn deny_pairing(&mut self, pairing_request_id: String, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.host);
        cx.spawn(async move |_this, _cx| {
            let _ = host.lock().await.deny_pairing_request(&pairing_request_id);
        })
        .detach();
    }

    /// Renders `asked_ms` for the Approval dialog's Asked row
    /// (docs/design/README.md, "Approval dialog"): "Just now" while the
    /// request was asked within `APPROVAL_ASKED_RECENT_MS`, otherwise the
    /// clock time in the machine's time zone. The clock-time form is covered
    /// by the doc example's assertion, not the dialog test, which pairs a
    /// freshly held request.
    fn render_asked(asked_ms: u64, now_ms: u64) -> String {
        if now_ms.saturating_sub(asked_ms) < APPROVAL_ASKED_RECENT_MS {
            return "Just now".to_string();
        }
        asked_clock_time(asked_ms)
    }

    /// The Approval dialog over its scrim, or `None` while no pending Pairing
    /// request asks for it (docs/design/README.md, "Approval dialog"; issue
    /// #85). The oldest pending request fills the dialog; the dialog shows one
    /// at a time, and the next appears after the current one resolves through
    /// the observation's next round-trip — approval, denial, expiry and a
    /// resolution made elsewhere all drop the request from the pending list.
    ///
    /// The dialog is a modal on the shell: the scrim covers the whole window
    /// (title bar, sidebar and main area), the 440 px dialog is centered on
    /// it, and both use the `docs/design/tokens.json` colors.
    fn render_approval_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let request = self.observed.pending_pairing_requests.first()?.clone();
        let pairing_request_id = request.pairing_request_id.clone();

        let title = SharedString::from(format!("{} wants to join", request.display_name));
        let device_value = SharedString::from(request.display_name.clone());
        let app_value = SharedString::from(request.browser.clone());
        let address_value = SharedString::from(request.remote_addr.clone());
        let asked_value = SharedString::from(Self::render_asked(request.asked_ms, now_wall_ms()));

        let detail_row = |id: &'static str, label: &'static str, value: SharedString| {
            div()
                .id(id)
                .test_support()
                .aria_label(value.clone())
                .flex()
                .items_center()
                .justify_between()
                .gap(px(16.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(colors::TEXT_SECONDARY))
                        .child(label),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(rgba(colors::TEXT_PRIMARY))
                        .child(value),
                )
        };

        Some(
            div()
                .id("approval-dialog-scrim")
                .test_support()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgba(colors::SCRIM))
                .child(
                    div()
                        .id("approval-dialog")
                        .test_support()
                        .w(px(APPROVAL_DIALOG_WIDTH))
                        .flex()
                        .flex_col()
                        .items_start()
                        .gap(px(16.))
                        .p(px(24.))
                        .rounded_lg()
                        .bg(rgba(colors::SURFACE))
                        .border_1()
                        .border_color(rgba(colors::BORDER))
                        .overflow_hidden()
                        .child(
                            div()
                                .id("approval-phone-badge")
                                .test_support()
                                .flex()
                                .items_center()
                                .justify_center()
                                .size(px(40.))
                                .rounded_full()
                                .bg(rgba(colors::ACCENT))
                                .text_color(rgba(colors::TEXT_ON_ACCENT))
                                .child(IconName::Phone),
                        )
                        .child(
                            div()
                                .id("approval-dialog-title")
                                .test_support()
                                .aria_label(title.clone())
                                .text_size(px(18.))
                                .text_color(rgba(colors::TEXT_PRIMARY))
                                .child(title),
                        )
                        .child(
                            div()
                                .id("approval-dialog-subtitle")
                                .test_support()
                                .aria_label(APPROVAL_SUBTITLE)
                                .text_size(px(13.))
                                .text_color(rgba(colors::TEXT_SECONDARY))
                                .child(APPROVAL_SUBTITLE),
                        )
                        .child(
                            div()
                                .id("approval-details")
                                .test_support()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .w_full()
                                .p(px(12.))
                                .rounded_md()
                                .bg(rgba(colors::RAISED))
                                .border_1()
                                .border_color(rgba(colors::BORDER))
                                .child(detail_row(
                                    "approval-detail-device",
                                    APPROVAL_DETAIL_DEVICE,
                                    device_value,
                                ))
                                .child(detail_row(
                                    "approval-detail-app",
                                    APPROVAL_DETAIL_APP,
                                    app_value,
                                ))
                                .child(detail_row(
                                    "approval-detail-address",
                                    APPROVAL_DETAIL_ADDRESS,
                                    address_value,
                                ))
                                .child(detail_row(
                                    "approval-detail-asked",
                                    APPROVAL_DETAIL_ASKED,
                                    asked_value,
                                )),
                        )
                        .child(widgets::inline_banner(
                            "approval-warning",
                            APPROVAL_WARNING,
                            Tone::Warning,
                        ))
                        .child(
                            div()
                                .id("approval-actions")
                                .test_support()
                                .flex()
                                .justify_end()
                                .gap(px(8.))
                                .w_full()
                                .child(
                                    Button::new("approval-deny")
                                        .secondary()
                                        .label(APPROVAL_DENY)
                                        .on_click(cx.listener({
                                            let pairing_request_id = pairing_request_id.clone();
                                            move |this, _, _window, cx| {
                                                this.deny_pairing(pairing_request_id.clone(), cx);
                                            }
                                        })),
                                )
                                .child(
                                    Button::new("approval-approve")
                                        .primary()
                                        .label(APPROVAL_APPROVE)
                                        .icon(IconName::Check)
                                        .on_click(cx.listener({
                                            let pairing_request_id = pairing_request_id.clone();
                                            move |this, _, _window, cx| {
                                                this.approve_pairing(
                                                    pairing_request_id.clone(),
                                                    cx,
                                                );
                                            }
                                        })),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// A dropdown label for `adapter`: its friendly name and IPv4 address.
    fn adapter_label(adapter: &NetworkAdapter) -> SharedString {
        SharedString::from(format!("{} ({})", adapter.name, adapter.ipv4))
    }

    /// The sidebar's server block: status pill, URL field, Start/Stop button
    /// and the security summary line with its Approval Toggle (docs/design/README.md),
    /// reflecting the observed control-face state (issue #84).
    fn render_server_block(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let running = self.server.is_running();
        let stopping = matches!(self.server, ServerState::Stopping);
        let busy = matches!(self.server, ServerState::Starting | ServerState::Stopping);
        let (pill_label, tone) = if running {
            ("Running", Tone::Success)
        } else {
            ("Stopped", Tone::Neutral)
        };
        let url = self.server.url().unwrap_or("Not running");
        let summary = if self.observed.approval_required {
            SECURITY_SUMMARY_ON
        } else {
            SECURITY_SUMMARY_OFF
        };

        let button = if running || stopping {
            Button::new("server-toggle")
                .secondary()
                .label("Stop")
                .icon(IconName::SquareStop)
        } else {
            Button::new("server-toggle")
                .primary()
                .label("Start server")
                .icon(IconName::Play)
        };

        div()
            .id("server-block")
            .test_support()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(12.))
            .p(px(16.))
            .child(widgets::status_pill("server-status-pill", pill_label, tone))
            .child(
                div()
                    .id("host-url")
                    .test_support()
                    .aria_label(SharedString::from(url))
                    .font_family(MONO_FONT)
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_SECONDARY))
                    .child(SharedString::from(url)),
            )
            .child(
                button
                    .disabled(busy)
                    .w_full()
                    .on_click(cx.listener(|this, _, _window, cx| this.toggle_server(cx))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id("security-summary")
                            .test_support()
                            .aria_label(SharedString::from(summary))
                            .text_size(px(12.))
                            .text_color(rgba(colors::TEXT_MUTED))
                            .child(SharedString::from(summary)),
                    )
                    .child(
                        widgets::toggle("approval-toggle", self.observed.approval_required)
                            .test_support()
                            .on_click(cx.listener(|this, _, _window, cx| this.toggle_approval(cx))),
                    ),
            )
    }

    /// The sidebar's nav list: Explorer, Connection and Settings switch the
    /// main area; Devices stays inert until #49.
    fn render_nav(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let explorer_selected = self.screen == Screen::Explorer;
        let connection_selected = self.screen == Screen::Connection;
        let settings_selected = self.screen == Screen::Settings;

        div()
            .id("sidebar-nav")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(12.))
            .child(
                widgets::nav_item(
                    "nav-explorer",
                    "Explorer",
                    IconName::Folder,
                    explorer_selected,
                )
                .test_support()
                .on_click(
                    cx.listener(|this, _, _window, cx| this.show_screen(Screen::Explorer, cx)),
                ),
            )
            .child(
                widgets::nav_item(
                    "nav-connection",
                    "Connection",
                    IconName::Globe,
                    connection_selected,
                )
                .test_support()
                .on_click(
                    cx.listener(|this, _, _window, cx| this.show_screen(Screen::Connection, cx)),
                ),
            )
            .child(
                widgets::nav_item("nav-devices", "Devices", IconName::Phone, false).test_support(),
            )
            .child(
                widgets::nav_item(
                    "nav-settings",
                    "Settings",
                    IconName::SlidersHorizontal,
                    settings_selected,
                )
                .test_support()
                .on_click(
                    cx.listener(|this, _, _window, cx| this.show_screen(Screen::Settings, cx)),
                ),
            )
    }

    /// The Connection screen: the adapter / port / address settings card and the
    /// password card beside the QR card (docs/design/README.md, "Connection").
    /// The Approval card is a later ticket; the password card is #60 and the
    /// pairing-token QR is #61.
    fn render_connection(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        // Re-encode the QR payload on every render, so the QR tracks the adapter
        // and port (#44) and the cached Pairing Token (#61): the address plus
        // `?pair_token=…` while a password is set and a token is cached, the
        // bare URL otherwise. The window never re-reads the control face or
        // expires the token here, so an expired or spent token keeps showing
        // until Regenerate (or a reload, Start, or set-password) replaces it.
        // `None` while stopped hides the code. Stored for the headless test to
        // compare against a freshly encoded payload.
        let qr = self
            .qr_payload()
            .as_deref()
            .and_then(qr::QrEncoding::encode);
        self.rendered_qr = qr.clone();

        let port_input = self.port_input.clone();
        let port_error = self.port_error;
        let address = self.connection_address();
        let picker_value = self
            .selected_adapter
            .as_ref()
            .map(Self::adapter_label)
            .unwrap_or_else(|| SharedString::from("No adapter"));
        let open = self.adapter_menu_open;
        let selected_ipv4 = self.selected_adapter.as_ref().map(|a| a.ipv4);

        let port_field = div()
            .id("port-field-row")
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                widgets::text_field("port-field", SharedString::from(port_input), true)
                    .test_support()
                    .track_focus(&self.port_focus)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.port_focus.focus(window, cx);
                    }))
                    .on_key_down(cx.listener(
                        |this,
                         event: &KeyDownEvent,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
                            if !this.port_focus.is_focused(window) {
                                return;
                            }
                            let key = event.keystroke.key.as_str();
                            if key == "backspace" {
                                this.port_input.pop();
                            } else if let Some(character) = event.keystroke.key_char.as_ref() {
                                if this.port_input.len() < PORT_INPUT_MAX_LEN
                                    && character
                                        .chars()
                                        .all(|character| character.is_ascii_digit())
                                {
                                    this.port_input.push_str(character);
                                } else {
                                    return;
                                }
                            } else {
                                return;
                            }
                            this.apply_port_input();
                            cx.notify();
                        },
                    )),
            );
        let port_field = match port_error {
            Some(error) => port_field
                .child(
                    div()
                        .id("port-error")
                        .test_support()
                        .aria_label(error)
                        .text_size(px(12.))
                        .text_color(rgba(colors::DANGER))
                        .child(error),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(colors::TEXT_MUTED))
                        .child(PORT_NOTE),
                ),
            None => port_field.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_MUTED))
                    .child(PORT_NOTE),
            ),
        };

        let options = open.then(|| {
            self.adapters
                .iter()
                .map(|adapter| {
                    let adapter = adapter.clone();
                    let selected = selected_ipv4 == Some(adapter.ipv4);
                    widgets::dropdown_option(
                        SharedString::from(format!("adapter-option-{}", adapter.index)),
                        Self::adapter_label(&adapter),
                        selected,
                    )
                    .test_support()
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.select_adapter(adapter.clone(), cx)
                    }))
                })
                .collect::<Vec<_>>()
        });

        div()
            .id("connection-screen")
            .test_support()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(32.))
            .gap(px(16.))
            .child(
                div()
                    .text_size(px(18.))
                    .text_color(rgba(colors::TEXT_PRIMARY))
                    .child("Connection"),
            )
            .child(
                div()
                    .id("connection-cards")
                    .flex()
                    .items_start()
                    .gap(px(16.))
                    .child(
                        div()
                            .id("connection-settings-column")
                            .test_support()
                            .w(px(480.))
                            .flex()
                            .flex_col()
                            .gap(px(16.))
                            .child(
                                div()
                                    .id("connection-card")
                                    .test_support()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .gap(px(16.))
                                    .p(px(16.))
                                    .rounded_lg()
                                    .bg(rgba(colors::SURFACE))
                                    .border_1()
                                    .border_color(rgba(colors::BORDER))
                                    .child(
                                        div()
                                            .id("connection-adapter-row")
                                            .flex()
                                            .flex_col()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(rgba(colors::TEXT_SECONDARY))
                                                    .child("Adapter"),
                                            )
                                            .child(
                                                widgets::dropdown(
                                                    "adapter-picker",
                                                    picker_value,
                                                    open,
                                                )
                                                .test_support()
                                                .on_click(cx.listener(|this, _, _window, cx| {
                                                    this.toggle_adapter_menu(cx)
                                                })),
                                            )
                                            .children(options.unwrap_or_default()),
                                    )
                                    .child(
                                        div()
                                            .id("connection-port-row")
                                            .flex()
                                            .flex_col()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(rgba(colors::TEXT_SECONDARY))
                                                    .child("Port"),
                                            )
                                            .child(port_field),
                                    )
                                    .child(
                                        div()
                                            .id("connection-address-row")
                                            .flex()
                                            .flex_col()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(rgba(colors::TEXT_SECONDARY))
                                                    .child("Address"),
                                            )
                                            .child(
                                                widgets::text_field(
                                                    "connection-url",
                                                    SharedString::from(address),
                                                    true,
                                                )
                                                .test_support(),
                                            ),
                                    ),
                            )
                            .child(self.render_password_card(cx)),
                    )
                    .child(self.render_qr_card(qr, cx)),
            )
    }

    /// The Settings screen (docs/design/README.md, "Settings"; issue #81): the
    /// screen title and, first, the Shared Folders card, then the Receive
    /// Folder and Transfers cards (#82). The General card (#83) sits below
    /// once its ticket lands.
    fn render_settings(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("settings-screen")
            .test_support()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(32.))
            .gap(px(16.))
            .child(
                div()
                    .id("settings-title")
                    .test_support()
                    .aria_label(SETTINGS_TITLE)
                    .text_size(px(18.))
                    .text_color(rgba(colors::TEXT_PRIMARY))
                    .child(SETTINGS_TITLE),
            )
            .child(
                div()
                    .id("settings-cards")
                    .w(px(480.))
                    .flex()
                    .flex_col()
                    .gap(px(16.))
                    .child(self.render_shared_folders_card(cx))
                    .child(self.render_receive_folder_card(cx))
                    .child(self.render_concurrency_card(cx)),
            )
    }

    /// The Receive Folder card (docs/design/README.md, "Settings"; issue #82):
    /// a mono TextField showing the control face's Receive Folder — the
    /// `<first Shared Folder>\Received` default while no choice is stored —
    /// or the coherent unset state while there is no Shared Folder and no
    /// choice either, plus the Browse… action behind the #80 picker seam.
    fn render_receive_folder_card(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut card = div()
            .id("receive-folder-card")
            .test_support()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(16.))
            .p(px(16.))
            .rounded_lg()
            .bg(rgba(colors::SURFACE))
            .border_1()
            .border_color(rgba(colors::BORDER))
            .child(
                div()
                    .id("receive-folder-title")
                    .test_support()
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_SECONDARY))
                    .child(RECEIVE_FOLDER_TITLE),
            );
        card = match &self.receive_folder {
            Some(folder) => card.child(
                div()
                    .id("receive-folder-row")
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        widgets::text_field(
                            "receive-folder-field",
                            SharedString::from(folder.to_string_lossy().into_owned()),
                            true,
                        )
                        .test_support(),
                    ),
            ),
            None => card.child(
                div()
                    .id("receive-folder-unset")
                    .test_support()
                    .aria_label(RECEIVE_FOLDER_UNSET)
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_MUTED))
                    .child(RECEIVE_FOLDER_UNSET),
            ),
        };
        card.child(
            Button::new("receive-folder-browse")
                .secondary()
                .label(RECEIVE_FOLDER_BROWSE)
                .icon(IconName::Folder)
                .on_click(cx.listener(|this, _, _window, cx| this.pick_and_set_receive_folder(cx))),
        )
    }

    /// The Transfers card (docs/design/README.md, "Settings"; issue #82):
    /// the card title follows the design's Settings section name; its
    /// concurrency field applies the limit the control face reports, editable
    /// with the port field's text-input pattern (focus, digits, validation); a
    /// draft below 1 shows the error and keeps the last valid limit.
    fn render_concurrency_card(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let concurrency_input = self.concurrency_input.clone();
        let concurrency_error = self.concurrency_error;

        let field = div()
            .id("concurrency-field-row")
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                widgets::text_field(
                    "concurrency-field",
                    SharedString::from(concurrency_input),
                    true,
                )
                .test_support()
                .track_focus(&self.concurrency_focus)
                .on_click(cx.listener(|this, _, window, cx| {
                    this.concurrency_focus.focus(window, cx);
                }))
                .on_key_down(cx.listener(
                    |this, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>| {
                        if !this.concurrency_focus.is_focused(window) {
                            return;
                        }
                        let key = event.keystroke.key.as_str();
                        if key == "backspace" {
                            this.concurrency_input.pop();
                        } else if let Some(character) = event.keystroke.key_char.as_ref() {
                            if this.concurrency_input.len() < CONCURRENCY_INPUT_MAX_LEN
                                && character
                                    .chars()
                                    .all(|character| character.is_ascii_digit())
                            {
                                this.concurrency_input.push_str(character);
                            } else {
                                return;
                            }
                        } else {
                            return;
                        }
                        this.apply_concurrency_input(cx);
                    },
                )),
            );
        let field = match concurrency_error {
            Some(error) => field.child(
                div()
                    .id("concurrency-error")
                    .test_support()
                    .aria_label(error)
                    .text_size(px(12.))
                    .text_color(rgba(colors::DANGER))
                    .child(error),
            ),
            None => field,
        };

        div()
            .id("concurrency-card")
            .test_support()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(16.))
            .p(px(16.))
            .rounded_lg()
            .bg(rgba(colors::SURFACE))
            .border_1()
            .border_color(rgba(colors::BORDER))
            .child(
                div()
                    .id("transfers-title")
                    .test_support()
                    .aria_label(TRANSFERS_TITLE)
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_SECONDARY))
                    .child(TRANSFERS_TITLE),
            )
            .child(field)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_MUTED))
                    .child(CONCURRENCY_NOTE),
            )
    }

    /// The Shared Folders card (docs/design/README.md, "Settings"; issue #81):
    /// one row per Shared Folder showing its canonical path with a Remove
    /// action, an empty state when none exist, and the "Add folder…" action
    /// behind the #80 picker seam. The list is the control face's, kept in
    /// step by this card's own actions.
    fn render_shared_folders_card(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.shared_folders.is_empty();
        let mut card = div()
            .id("shared-folders-card")
            .test_support()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(16.))
            .p(px(16.))
            .rounded_lg()
            .bg(rgba(colors::SURFACE))
            .border_1()
            .border_color(rgba(colors::BORDER))
            .child(
                div()
                    .id("shared-folders-title")
                    .test_support()
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_SECONDARY))
                    .child(SHARED_FOLDERS_TITLE),
            );
        if empty {
            card = card.child(
                div()
                    .id("shared-folders-empty")
                    .test_support()
                    .aria_label(SHARED_FOLDERS_EMPTY)
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_MUTED))
                    .child(SHARED_FOLDERS_EMPTY),
            );
        } else {
            let rows = self
                .shared_folders
                .iter()
                .enumerate()
                .map(|(index, folder)| {
                    let folder = folder.clone();
                    let path = folder.to_string_lossy().into_owned();
                    div()
                        .id(SharedString::from(format!("shared-folder-row-{index}")))
                        .test_support()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(12.))
                        .w_full()
                        .px(px(10.))
                        .py(px(8.))
                        .rounded_md()
                        .bg(rgba(colors::RAISED))
                        .border_1()
                        .border_color(rgba(colors::BORDER))
                        .child(
                            div()
                                .id(SharedString::from(format!("shared-folder-path-{index}")))
                                .test_support()
                                .aria_label(SharedString::from(path.clone()))
                                .font_family(MONO_FONT)
                                .text_size(px(12.))
                                .text_color(rgba(colors::TEXT_PRIMARY))
                                .truncate()
                                .child(SharedString::from(path)),
                        )
                        .child(
                            Button::new(SharedString::from(format!(
                                "shared-folder-remove-{index}"
                            )))
                            .danger()
                            .label(REMOVE_FOLDER_ACTION)
                            .on_click(cx.listener(
                                move |this, _, _window, cx| {
                                    this.remove_shared_folder(folder.clone(), cx)
                                },
                            )),
                        )
                });
            card = card.child(
                div()
                    .id("shared-folders-list")
                    .test_support()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .children(rows),
            );
        }
        card.child(
            Button::new("shared-folders-add")
                .secondary()
                .label(ADD_FOLDER_ACTION)
                .icon(IconName::FolderPlus)
                .on_click(cx.listener(|this, _, _window, cx| this.pick_and_add_shared_folder(cx))),
        )
    }

    /// The password card (docs/design/README.md, "Connection"): its set/unset
    /// state read from the control face, plus the inline set form or remove
    /// confirmation (issue #60). Sits below the adapter/port/address card in the
    /// same settings column.
    fn render_password_card(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let (pill, tone) = if self.password_set {
            (PASSWORD_SET_PILL, Tone::Success)
        } else {
            (PASSWORD_UNSET_PILL, Tone::Neutral)
        };
        let body = if self.password_set {
            PASSWORD_SET_BODY
        } else {
            PASSWORD_UNSET_BODY
        };

        // The inline set form's two text inputs, consistent with the port field:
        // a TextField atom plus focus tracking and keystroke handling. The
        // plaintext lives only in these fields (and their backing drafts),
        // cleared on submit or cancel.
        let build_password_input = |id: &'static str,
                                    field: PasswordField,
                                    value: SharedString,
                                    focus: FocusHandle,
                                    cx: &mut Context<Self>| {
            widgets::text_field(id, value, false)
                .test_support()
                .track_focus(&focus)
                .on_click({
                    let focus = focus.clone();
                    cx.listener(move |_this, _, window, cx| {
                        focus.focus(window, cx);
                    })
                })
                .on_key_down({
                    let focus = focus.clone();
                    cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        if !focus.is_focused(window) {
                            return;
                        }
                        this.handle_password_key(field, event);
                        cx.notify();
                    })
                })
        };

        let action: AnyElement = match self.password_flow {
            PasswordFlow::Idle => {
                if self.password_set {
                    Button::new("password-remove-action")
                        .danger()
                        .label(PASSWORD_REMOVE_ACTION)
                        .on_click(cx.listener(|this, _, _window, cx| this.open_password_remove(cx)))
                        .into_any_element()
                } else {
                    Button::new("password-set-action")
                        .primary()
                        .label(PASSWORD_SET_ACTION)
                        .on_click(cx.listener(|this, _, _window, cx| this.open_password_form(cx)))
                        .into_any_element()
                }
            }
            PasswordFlow::Set => {
                let enter = SharedString::from(self.password_enter.clone());
                let confirm = SharedString::from(self.password_confirm.clone());
                let enter_field = build_password_input(
                    "password-enter-field",
                    PasswordField::Enter,
                    enter,
                    self.password_enter_focus.clone(),
                    cx,
                );
                let confirm_field = build_password_input(
                    "password-confirm-field",
                    PasswordField::Confirm,
                    confirm,
                    self.password_confirm_focus.clone(),
                    cx,
                );

                let enter_row = div()
                    .id("password-enter-row")
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(colors::TEXT_SECONDARY))
                            .child(PASSWORD_ENTER_LABEL),
                    )
                    .child(enter_field);
                let confirm_row = div()
                    .id("password-confirm-row")
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(colors::TEXT_SECONDARY))
                            .child(PASSWORD_CONFIRM_LABEL),
                    )
                    .child(confirm_field);

                let mut form = div()
                    .id("password-form")
                    .test_support()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(enter_row)
                    .child(confirm_row);
                if let Some(error) = self.password_error {
                    form = form.child(
                        div()
                            .id("password-error")
                            .test_support()
                            .aria_label(error)
                            .text_size(px(12.))
                            .text_color(rgba(colors::DANGER))
                            .child(error),
                    );
                }
                form.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            Button::new("password-cancel")
                                .secondary()
                                .label(PASSWORD_CANCEL)
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.cancel_password_flow(cx)
                                })),
                        )
                        .child(
                            Button::new("password-submit")
                                .primary()
                                .label(PASSWORD_SUBMIT)
                                .on_click(
                                    cx.listener(|this, _, _window, cx| this.submit_password(cx)),
                                ),
                        ),
                )
                .into_any_element()
            }
            PasswordFlow::Remove => div()
                .id("password-remove-confirm")
                .test_support()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(rgba(colors::TEXT_SECONDARY))
                        .child(PASSWORD_REMOVE_BODY),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            Button::new("password-remove-cancel")
                                .secondary()
                                .label(PASSWORD_CANCEL)
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.cancel_password_flow(cx)
                                })),
                        )
                        .child(
                            Button::new("password-remove-confirm-button")
                                .danger()
                                .label(PASSWORD_REMOVE_CONFIRM)
                                .on_click(cx.listener(|this, _, _window, cx| {
                                    this.confirm_remove_password(cx)
                                })),
                        ),
                )
                .into_any_element(),
        };

        div()
            .id("password-card")
            .test_support()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(16.))
            .p(px(16.))
            .rounded_lg()
            .bg(rgba(colors::SURFACE))
            .border_1()
            .border_color(rgba(colors::BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgba(colors::TEXT_SECONDARY))
                            .child(PASSWORD_TITLE),
                    )
                    .child(widgets::status_pill("password-status-pill", pill, tone)),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_MUTED))
                    .child(body),
            )
            .child(action)
    }

    /// The QR card beside the settings card (docs/design/README.md,
    /// "Connection"): the composed URL's QR, or an unavailable note while
    /// stopped. While a password is set the card also carries the Regenerate
    /// control and the single-use expiry note (issue #61); with no password
    /// there is no Pairing Token to regenerate, so both are absent.
    fn render_qr_card(
        &self,
        qr: Option<qr::QrEncoding>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let body: AnyElement = match qr {
            Some(encoding) => div()
                .id("connection-qr-code")
                .test_support()
                .size(px(qr::AREA_SIZE))
                .child(qr::square(encoding))
                .into_any_element(),
            None => div()
                .id("connection-qr-unavailable")
                .test_support()
                .aria_label(QR_UNAVAILABLE)
                .flex()
                .items_center()
                .justify_center()
                .size(px(qr::AREA_SIZE))
                .p(px(16.))
                .rounded_md()
                .border_1()
                .border_color(rgba(colors::BORDER))
                .text_size(px(12.))
                .text_color(rgba(colors::TEXT_MUTED))
                .child(QR_UNAVAILABLE)
                .into_any_element(),
        };

        // The token-only controls appear exactly while a password is set: the
        // expiry note states the Pairing Token's rules and Regenerate swaps the
        // token the QR carries (issue #61).
        let token_controls = self.password_set.then(|| {
            div()
                .id("qr-token-controls")
                .test_support()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .id("qr-expiry-note")
                        .test_support()
                        .aria_label(QR_EXPIRY_NOTE)
                        .flex()
                        .items_start()
                        .gap(px(6.))
                        .text_size(px(12.))
                        .text_color(rgba(colors::TEXT_MUTED))
                        .child(IconName::Info)
                        .child(QR_EXPIRY_NOTE),
                )
                .child(
                    Button::new("qr-regenerate")
                        .secondary()
                        .label(QR_REGENERATE)
                        .icon(IconName::RefreshCw)
                        .on_click(cx.listener(|this, _, _window, cx| this.regenerate_qr_token(cx))),
                )
        });

        let mut card = div()
            .id("connection-qr-card")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(16.))
            .rounded_lg()
            .bg(rgba(colors::SURFACE))
            .border_1()
            .border_color(rgba(colors::BORDER))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_SECONDARY))
                    .child(QR_TITLE),
            )
            .child(body)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_MUTED))
                    .child(QR_NOTE),
            );
        if let Some(controls) = token_controls {
            card = card.child(controls);
        }
        card
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(colors::WINDOW))
            .text_color(rgba(colors::TEXT_PRIMARY))
            .child(
                div()
                    .id("title-bar")
                    .test_support()
                    .h(px(TITLE_BAR_HEIGHT))
                    .w_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .px(px(16.))
                    .bg(rgba(colors::SIDEBAR))
                    .border_b_1()
                    .border_color(rgba(colors::BORDER))
                    .child("Phone–PC File Transfer"),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("sidebar")
                            .test_support()
                            .w(px(SIDEBAR_WIDTH))
                            .h_full()
                            .flex_shrink_0()
                            .flex()
                            .flex_col()
                            .bg(rgba(colors::SIDEBAR))
                            .border_r_1()
                            .border_color(rgba(colors::BORDER))
                            .child(self.render_server_block(cx))
                            .child(self.render_nav(cx))
                            .child(div().flex_1())
                            .child(div().id("sidebar-footer").px(px(12.)).pb(px(12.)).child(
                                widgets::inline_banner(
                                    "plain-http-notice",
                                    PLAIN_HTTP_NOTICE,
                                    Tone::Warning,
                                ),
                            )),
                    )
                    .child({
                        let content: AnyElement = match self.screen {
                            Screen::Explorer => div()
                                .id("explorer-placeholder")
                                .test_support()
                                .text_color(rgba(colors::TEXT_MUTED))
                                .child("Main area")
                                .into_any_element(),
                            Screen::Connection => self.render_connection(cx).into_any_element(),
                            Screen::Settings => self.render_settings(cx).into_any_element(),
                        };
                        // The main area is a column, so the first-Start
                        // firewall explanation can sit above the screen
                        // content like a dialog's warning InlineBanner
                        // (docs/design/README.md, "Approval dialog").
                        let mut area = div()
                            .id("main-area")
                            .test_support()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .bg(rgba(colors::WINDOW))
                            .flex()
                            .flex_col();
                        if self.firewall_tip_visible {
                            area = area.child(
                                div()
                                    .id("firewall-explanation-row")
                                    .px(px(32.))
                                    .pt(px(24.))
                                    .child(widgets::inline_banner(
                                        "firewall-explanation",
                                        FIREWALL_EXPLANATION,
                                        Tone::Warning,
                                    )),
                            );
                        }
                        area.child(div().flex_1().min_h_0().flex().child(content))
                    }),
            );
        // The Approval dialog is a modal on the shell: it overlays the whole
        // window above every region (issue #85).
        if let Some(dialog) = self.render_approval_dialog(cx) {
            root.child(dialog)
        } else {
            root
        }
    }
}

/// The window options for the Host window: one dark 1440 × 900 window.
///
/// The OS title bar carries the window controls, including close, which quits
/// the app; the design's 40 px title bar is drawn inside the shell under it.
pub fn shell_window_options(cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::centered(
            None,
            size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)),
            cx,
        )),
        titlebar: Some(gpui_kit::TitlebarOptions {
            title: Some("Phone–PC File Transfer".into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// Opens the Host window's shell around the given Host.
pub fn open_shell(
    cx: &mut App,
    host: SharedHost,
) -> gpui_kit::Task<gpui_kit::Result<(gpui_kit::AnyWindowHandle, Entity<Shell>)>> {
    gpui_kit::open_window(shell_window_options(cx), cx, move |window, cx| {
        cx.new(|cx| Shell::new(window, cx, Arc::clone(&host)))
    })
}

/// Stops the Host on its own runtime and waits until the port is released.
///
/// The quit handler runs this before the process exits, so closing the window
/// never leaves a listener behind.
pub async fn stop_host(runtime: &tokio::runtime::Handle, host: SharedHost) {
    let _ = runtime
        .spawn(async move {
            host.lock().await.stop().await;
        })
        .await;
}

/// The wall-clock time in milliseconds since the Unix epoch: what the dialog
/// compares a request's control-face `asked_ms` against for the Just-now rule.
fn now_wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

/// The clock time of `asked_ms` in the machine's time zone, as the dialog's
/// Asked row shows it after the Just-now window has passed: `H:MM` with a
/// lowercase `am`/`pm`, so a 24-hour clock never appears at a 12-hour one.
///
/// The minutes stay zero-padded (`9:05`, not `9:5`); the hour keeps its own
/// width so `10:16` and `9:05` sort visually as they do in speech.
fn asked_clock_time(asked_ms: u64) -> String {
    let Some(timestamp) = jiff::Timestamp::from_millisecond(asked_ms as i64).ok() else {
        return String::new();
    };
    let zoned = timestamp.to_zoned_datetime(jiff::tz::TimeZone::system());
    let datetime = zoned.datetime();
    let (hour_12, meridiem) = match datetime.hour() {
        0 => (12, "am"),
        hour @ 1..=11 => (hour, "am"),
        12 => (12, "pm"),
        hour => (hour - 12, "pm"),
    };
    format!("{hour_12}:{:02} {meridiem}", datetime.minute())
}

/// The dialog's Asked rendering, for the seam the tests assert through.
#[cfg(test)]
fn rendered_asked(asked_ms: u64) -> String {
    Shell::render_asked(asked_ms, now_wall_ms())
}

/// Boots the Host window: a dedicated multi-thread tokio runtime, a stopped
/// Host on it, and one dark window. Closing the window stops the Host and
/// quits the process.
pub fn run() {
    let runtime = Arc::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("the Host server runtime should build"),
    );
    let host: SharedHost = Arc::new(Mutex::new(Host::new(runtime.handle().clone())));

    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .with_quit_mode(gpui_kit::QuitMode::LastWindowClosed)
        .run(move |cx| {
            gpui_kit::init(cx);
            stop_host_on_quit(cx, Arc::clone(&runtime), Arc::clone(&host));
            open_shell(cx, host).detach_and_log_err(cx);
        });
}

/// Registers the quit handler that stops the Host before the process exits.
fn stop_host_on_quit(cx: &mut App, runtime: Arc<tokio::runtime::Runtime>, host: SharedHost) {
    // Detached: the observer lives until the App itself is torn down at quit.
    cx.on_app_quit(move |_| {
        let runtime = Arc::clone(&runtime);
        let host = Arc::clone(&host);
        async move { stop_host(runtime.handle(), host).await }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::base::Root;
    use gpui_kit::test::{TestAppContextExt as _, TestWindowExt as _};
    use gpui_kit::TestAppContext;
    use std::path::Path;
    use std::time::{Duration, Instant};
    use tempfile::TempDir;

    /// The shell under test, plus the Host runtime it runs on. The runtime is
    /// kept alive for the whole test so the Host's tasks can complete.
    struct TestShell {
        window: gpui_kit::AnyWindowHandle,
        shell: Entity<Shell>,
        runtime: Arc<tokio::runtime::Runtime>,
        /// The app-data folder a helper created for the Host's settings, kept
        /// alive for the whole test. `None` when the caller owns it.
        _app_data: Option<TempDir>,
    }

    /// Opens the shell in a headless 1440 × 900 window, backed by a real Host
    /// runtime so Start and Stop do real work.
    fn open_shell_window(cx: &mut TestAppContext) -> TestShell {
        let runtime = Arc::new(test_runtime());
        let host: SharedHost = Arc::new(Mutex::new(Host::new(runtime.handle().clone())));
        open_shell_window_for(cx, host, runtime, None)
    }

    /// Opens the shell around a Host that reports a fixed adapter list, so the
    /// Connection screen's default selection and URL composition are
    /// deterministic and never touch the real interfaces. The Host's settings
    /// live in a fresh temporary app-data folder, so persisted port/adapter
    /// state never leaks in from the real user profile (issue #45).
    fn open_shell_window_with_adapters(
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
    fn open_shell_window_with_app_data(cx: &mut TestAppContext, app_data: &Path) -> TestShell {
        let adapters = adapters(&[(1, "Ethernet", "192.168.1.5")]);
        open_shell_window_with_app_data_and_adapters(cx, app_data, adapters)
    }

    /// Opens the shell around a Host whose settings live in `app_data` and that
    /// reports `adapters`, so a persistence test can relaunch over the same
    /// store and observe the reloaded values (issue #45).
    fn open_shell_window_with_app_data_and_adapters(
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
    fn open_shell_window_with_password_store(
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
    fn open_shell_window_with_host(cx: &mut TestAppContext) -> (TestShell, SharedHost) {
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
    fn open_shell_window_with_picker(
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
    fn runtime_shared_folders(
        runtime: &tokio::runtime::Runtime,
        host: &SharedHost,
    ) -> Vec<PathBuf> {
        let host = Arc::clone(host);
        runtime.block_on(async move { host.lock().await.shared_folders() })
    }

    /// Reads the Host's `password_required` state (what `GET /api/host` reports)
    /// off its own runtime, for a non-async test thread (issue #60).
    fn password_required(runtime: &tokio::runtime::Runtime, host: &SharedHost) -> bool {
        let host = Arc::clone(host);
        runtime.block_on(async move { host.lock().await.password_required() })
    }

    /// Reads the Host's `approval_required` state (what `GET /api/host`
    /// reports) off its own runtime, for a non-async test thread (issue #84).
    fn approval_required(runtime: &tokio::runtime::Runtime, host: &SharedHost) -> bool {
        let host = Arc::clone(host);
        runtime.block_on(async move { host.lock().await.approval_required() })
    }

    /// Reads `approval_required` the way a Web Client sees it: `GET /api/host`
    /// against the running Host (docs/host-api.md §4.1), off its own runtime.
    fn http_approval_required(runtime: &tokio::runtime::Runtime, url: &str) -> bool {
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
    const WEB_CLIENT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
         AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

    /// The response of a Web Client `POST /api/pair`: the status, the JSON body
    /// and the `Set-Cookie` header, if any (docs/host-api.md §4.2).
    struct PairResponse {
        status: u16,
        body: serde_json::Value,
        cookie: Option<String>,
    }

    /// POSTs a Web Client Pairing request to the running Host, off its own
    /// runtime (issue #84).
    fn post_pair(runtime: &tokio::runtime::Runtime, url: &str) -> PairResponse {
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
    fn click_approval_toggle(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("approval-toggle", cx);
        })
        .unwrap();
    }

    /// Clicks the sidebar's Start/Stop button through its id.
    fn click_server_toggle(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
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
    async fn past_poll_rounds(cx: &mut TestAppContext, rounds: u32) {
        for _ in 0..rounds {
            cx.executor()
                .timer(OBSERVATION_INTERVAL + Duration::from_millis(50))
                .await;
            cx.run_until_parked();
        }
    }

    /// A fixed adapter list, in the given (index, name, IPv4) order.
    fn adapters(list: &[(u32, &str, &str)]) -> Vec<NetworkAdapter> {
        list.iter()
            .map(|(index, name, ip)| NetworkAdapter {
                index: *index,
                name: (*name).to_string(),
                ipv4: ip.parse().expect("a valid IPv4 literal in the fixture"),
            })
            .collect()
    }

    /// The single-thread Host runtime the window tests use.
    fn test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(1)
            .build()
            .expect("the test Host runtime should build")
    }

    /// Opens the shell around `host` on `runtime`, which the returned
    /// `TestShell` keeps alive for the whole test.
    fn open_shell_window_for(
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
    fn open_shell_window_with(
        cx: &mut TestAppContext,
        host: SharedHost,
        runtime: Arc<tokio::runtime::Runtime>,
        app_data: Option<TempDir>,
        folder_picker: Box<dyn folder_picker::FolderPicker>,
    ) -> TestShell {
        let mut built = None;
        let build = |window: &mut Window, cx: &mut Context<Root>| {
            let shell = cx
                .new(|cx| Shell::with_folder_picker(window, cx, Arc::clone(&host), folder_picker));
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
    fn wait_for_server_state(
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
    /// UI rather than the entity.
    fn wait_for_window(
        cx: &mut TestAppContext,
        window: gpui_kit::AnyWindowHandle,
        mut ready: impl FnMut(&mut Window, &mut App) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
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

    #[gpui_kit::test]
    fn the_title_bar_spans_the_window_top(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let TestShell { window, .. } = open_shell_window(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            let title_bar = window.find("title-bar").bounds();
            assert_eq!(
                title_bar.size.width,
                px(WINDOW_WIDTH),
                "the title bar spans the full window width"
            );
            assert_eq!(
                title_bar.size.height,
                px(TITLE_BAR_HEIGHT),
                "the title bar is 40 px tall"
            );
            assert_eq!(
                title_bar.origin.x,
                px(0.),
                "the title bar starts at the left"
            );
            assert_eq!(title_bar.origin.y, px(0.), "the title bar sits at the top");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_sidebar_sits_below_the_title_bar_at_264px(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let TestShell { window, .. } = open_shell_window(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            let sidebar = window.find("sidebar").bounds();
            assert_eq!(
                sidebar.size.width,
                px(SIDEBAR_WIDTH),
                "the sidebar is 264 px wide"
            );
            assert_eq!(
                sidebar.size.height,
                px(WINDOW_HEIGHT - TITLE_BAR_HEIGHT),
                "the sidebar fills the height below the title bar"
            );
            assert_eq!(sidebar.origin.x, px(0.), "the sidebar hugs the left edge");
            assert_eq!(
                sidebar.origin.y,
                px(TITLE_BAR_HEIGHT),
                "the sidebar starts under the title bar"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_main_area_fills_the_space_beside_the_sidebar(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let TestShell { window, .. } = open_shell_window(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            let main_area = window.find("main-area").bounds();
            assert_eq!(
                main_area.origin.x,
                px(SIDEBAR_WIDTH),
                "the main area starts to the right of the sidebar"
            );
            assert_eq!(
                main_area.origin.y,
                px(TITLE_BAR_HEIGHT),
                "the main area starts under the title bar"
            );
            assert_eq!(
                main_area.size.width,
                px(WINDOW_WIDTH - SIDEBAR_WIDTH),
                "the main area fills the remaining width"
            );
            assert_eq!(
                main_area.size.height,
                px(WINDOW_HEIGHT - TITLE_BAR_HEIGHT),
                "the main area fills the height below the title bar"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_sidebar_shows_the_stopped_server_block(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let TestShell { window, shell, .. } = open_shell_window(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("server-status-pill").label(),
                Some("Stopped"),
                "a stopped Host shows the neutral Stopped pill"
            );
            assert_eq!(
                window.find("host-url").label(),
                Some("Not running"),
                "a stopped Host shows Not running in place of the URL"
            );
            assert_eq!(
                window.find("server-toggle").label(),
                Some("Start server"),
                "the stopped state shows the primary Start server button"
            );
        })
        .unwrap();

        assert!(
            cx.read(|cx| shell.read(cx).server_state().url().is_none()),
            "the entity reports no URL while stopped"
        );
    }

    #[gpui_kit::test]
    fn the_sidebar_renders_the_nav_list_with_explorer_selected(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let TestShell { window, .. } = open_shell_window(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(window.find("nav-explorer").label(), Some("Explorer"));
            assert_eq!(
                window.find("nav-explorer").selected(),
                Some(true),
                "Explorer is the selected NavItem"
            );
            assert_eq!(window.find("nav-connection").label(), Some("Connection"));
            assert_eq!(
                window.find("nav-connection").selected(),
                Some(false),
                "Connection is inert and unselected"
            );
            assert_eq!(window.find("nav-devices").label(), Some("Devices"));
            assert_eq!(window.find("nav-devices").selected(), Some(false));
            assert_eq!(window.find("nav-settings").label(), Some("Settings"));
            assert_eq!(window.find("nav-settings").selected(), Some(false));
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_plain_http_notice_is_pinned_at_the_sidebar_bottom(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let TestShell { window, .. } = open_shell_window(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            let notice = window.find("plain-http-notice");
            assert!(
                notice.visible(),
                "the plain-HTTP notice is visible while stopped"
            );
            assert_eq!(
                notice.label(),
                Some(PLAIN_HTTP_NOTICE),
                "the notice names plain HTTP and the lack of encryption"
            );

            let sidebar = window.find("sidebar").bounds();
            let bounds = notice.bounds();
            let gap =
                sidebar.origin.y + sidebar.size.height - (bounds.origin.y + bounds.size.height);
            assert!(
                gap >= px(0.) && gap <= px(16.),
                "the notice is pinned to the sidebar bottom (gap: {gap:?})"
            );
            assert!(
                bounds.origin.y > window.find("nav-settings").bounds().origin.y,
                "the notice sits below the nav list"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn clicking_start_runs_the_host_then_stop_returns_it_to_stopped(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        // The Host completes its start on a real tokio thread, which wakes the
        // GPUI task from another thread; allow parking so the deterministic
        // scheduler accepts that cross-thread wake.
        cx.executor().allow_parking();
        // The `runtime` binding stays alive for the whole test: dropping it
        // would drop the Host's tasks, so Start would never report Running.
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        let shown_url = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);

                assert_eq!(
                    window.find("server-status-pill").label(),
                    Some("Running"),
                    "the pill turns success Running after Start"
                );
                let url = window.find("host-url");
                let url = url.label().expect("the URL is shown");
                assert!(
                    url.starts_with("http://"),
                    "the running Host shows its bound URL, got: {url}"
                );
                assert_eq!(
                    window.find("server-toggle").label(),
                    Some("Stop"),
                    "the button swaps to Stop while running"
                );
                assert!(
                    window.find("plain-http-notice").visible(),
                    "the plain-HTTP notice stays visible while running"
                );
                url.to_string()
            })
            .unwrap();

        let url = cx.read(|cx| {
            shell
                .read(cx)
                .server_state()
                .url()
                .expect("the entity holds the URL")
                .to_string()
        });
        assert_eq!(url, shown_url, "the entity and the UI agree on the URL");
        assert!(
            std::net::TcpStream::connect(url.trim_start_matches("http://")).is_ok(),
            "Start started the Host's control face at {url}"
        );

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Stopped));

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("server-status-pill").label(),
                Some("Stopped"),
                "the pill returns to neutral Stopped after Stop"
            );
            assert_eq!(
                window.find("host-url").label(),
                Some("Not running"),
                "Stop clears the URL back to Not running"
            );
            assert_eq!(
                window.find("server-toggle").label(),
                Some("Start server"),
                "the button swaps back to Start server"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn pressing_start_twice_starts_one_host(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        // The `runtime` binding stays alive for the whole test: dropping it
        // would drop the Host's tasks, so Start would never report Running.
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);

            window.render_frame(cx);
            assert_eq!(
                window.find("server-toggle").disabled(),
                Some(true),
                "the button is disabled while the Host is starting"
            );
            // A second press while starting is guarded and does nothing.
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        let url = cx.read(|cx| {
            shell
                .read(cx)
                .server_state()
                .url()
                .expect("the Host runs once with one URL")
                .to_string()
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("host-url").label().map(str::to_string),
                Some(url.clone()),
                "a double press still leads to exactly one running Host"
            );
        })
        .unwrap();
    }

    /// The first Start shows the Windows Firewall explanation, records the
    /// flag in the app-data settings store, and still starts the Host. A later
    /// Start in the same process skips the explanation (issue #40).
    #[gpui_kit::test]
    fn the_first_start_shows_the_firewall_explanation_once_and_keeps_start_working(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = open_shell_window_with_app_data(cx, app_data.path());

        // Nothing is explained before the first Start.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("firewall-explanation").is_none(),
                "the explanation waits for the first Start"
            );
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        // The first Start shows the explanation and still reaches Running.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            let banner = window.find("firewall-explanation");
            assert!(
                banner.visible(),
                "the first Start shows the firewall explanation"
            );
            let message = banner
                .label()
                .expect("the explanation carries its message")
                .to_lowercase();
            assert!(
                message.contains("firewall"),
                "the explanation names the firewall, got: {message}"
            );
            assert!(
                message.contains("private networks"),
                "the explanation says to allow access on Private networks, got: {message}"
            );
            assert!(
                window
                    .find("host-url")
                    .label()
                    .is_some_and(|url| url.starts_with("http://")),
                "the Host still started"
            );
        })
        .unwrap();

        // The flag was written: a fresh Host over the same app-data sees it.
        let relaunched = Host::with_app_data(runtime.handle().clone(), app_data.path(), || {
            Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
        });
        assert!(
            relaunched.firewall_explanation_seen(),
            "the first Start records the flag in the settings store"
        );

        // Stop, then Start again in the same process: no explanation, and
        // Start still succeeds.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Stopped));

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert!(
                window.try_find("firewall-explanation").is_none(),
                "a later Start in the same process skips the explanation"
            );
            assert!(
                window
                    .find("host-url")
                    .label()
                    .is_some_and(|url| url.starts_with("http://")),
                "the second Start still runs the Host"
            );
        })
        .unwrap();
    }

    /// A fresh launch with the persisted flag already set shows no explanation
    /// on Start (issue #40).
    #[gpui_kit::test]
    fn a_fresh_launch_with_the_flag_set_shows_no_firewall_explanation(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");

        // A previous first Start recorded the flag.
        {
            let runtime = test_runtime();
            let mut previous =
                Host::with_app_data(runtime.handle().clone(), app_data.path(), || {
                    Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
                });
            previous
                .set_firewall_explanation_seen(true)
                .expect("recording the explanation should persist");
        }

        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_app_data(cx, app_data.path());
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert!(
                window.try_find("firewall-explanation").is_none(),
                "a fresh launch with the flag set shows no explanation"
            );
            assert!(
                window
                    .find("host-url")
                    .label()
                    .is_some_and(|url| url.starts_with("http://")),
                "Start still runs the Host"
            );
        })
        .unwrap();
    }

    /// The quit handler's cleanup step: a running Host is stopped on its own
    /// runtime and releases its port, so nothing lingers behind the window.
    #[tokio::test(flavor = "multi_thread")]
    async fn stopping_a_running_host_on_quit_releases_its_port() {
        let mut host = Host::new(tokio::runtime::Handle::current());
        let bound = host
            .start(BindSpec::Loopback)
            .await
            .expect("the Host should start");
        let addr = format!("{}:{}", bound.ip, bound.port);

        stop_host(
            &tokio::runtime::Handle::current(),
            Arc::new(Mutex::new(host)),
        )
        .await;

        assert!(
            tokio::net::TcpStream::connect(&addr).await.is_err(),
            "the quit handler stops the Host and releases its port"
        );
    }

    #[gpui_kit::test]
    fn clicking_connection_switches_the_main_area_and_explorer_stays_the_default(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let TestShell { window, .. } = open_shell_window(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(window.find("nav-explorer").selected(), Some(true));
            assert_eq!(window.find("nav-connection").selected(), Some(false));
            assert!(
                window.try_find("connection-screen").is_none(),
                "Explorer is the default screen"
            );
            assert!(
                window.find("explorer-placeholder").visible(),
                "the main area shows the Explorer placeholder"
            );
        })
        .unwrap();

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("nav-connection").selected(),
                Some(true),
                "clicking Connection selects it"
            );
            assert_eq!(
                window.find("nav-explorer").selected(),
                Some(false),
                "Explorer is no longer selected"
            );
            assert!(
                window.find("connection-screen").visible(),
                "the main area switches to the Connection screen"
            );
            assert!(window.try_find("explorer-placeholder").is_none());
        })
        .unwrap();

        cx.update_window(window, |_, window, cx| {
            // Devices stays inert: clicking it changes nothing.
            window.render_frame(cx);
            window.click("nav-devices", cx);
            window.render_frame(cx);

            assert_eq!(
                window.find("nav-connection").selected(),
                Some(true),
                "the Devices nav item is inert"
            );
            assert!(
                window.find("connection-screen").visible(),
                "the Connection screen stays on an inert click"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_connection_screen_defaults_to_the_private_lan_adapter_and_updates_the_url_on_change(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_adapters(
            cx,
            adapters(&[(1, "Ethernet", "192.168.1.5"), (5, "vEthernet", "10.0.0.2")]),
        );

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();

        // The adapter list loads through the control face; the private-LAN
        // adapter with the lowest index (Ethernet, not vEthernet) is default.
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("Ethernet (192.168.1.5)".to_string())
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("port-field").label(),
                Some("45152"),
                "the port field shows the preferred port"
            );
            assert_eq!(
                window.find("connection-url").label(),
                Some("Not running"),
                "a stopped Host reads Not running"
            );
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });

        let bound_port = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .trim_start_matches("http://192.168.1.5:")
                    .to_string()
            })
            .unwrap();
        assert!(
            !bound_port.is_empty(),
            "the URL carries the actually bound port"
        );

        // Open the picker and select the other adapter, while the Host runs.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("adapter-picker", cx);
        })
        .unwrap();

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("adapter-picker").expanded(),
                Some(true),
                "the picker opens"
            );
            assert_eq!(
                window.find("adapter-option-1").label(),
                Some("Ethernet (192.168.1.5)"),
                "the injected adapters are listed"
            );
            assert_eq!(
                window.find("adapter-option-5").label(),
                Some("vEthernet (10.0.0.2)")
            );
            window.click("adapter-option-5", cx);
        })
        .unwrap();

        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://10.0.0.2:"))
        });

        let new_url = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();
        assert_eq!(
            new_url,
            format!("http://10.0.0.2:{bound_port}"),
            "the URL updates to the other adapter on the same bound port"
        );

        assert!(
            cx.read(|cx| shell.read(cx).server_state().is_running()),
            "changing the adapter never restarts the Host"
        );
        assert!(
            std::net::TcpStream::connect(("127.0.0.1", bound_port.parse::<u16>().unwrap())).is_ok(),
            "the same Host still answers on the same bound port"
        );
    }

    #[gpui_kit::test]
    fn a_changed_port_applies_on_the_next_start_and_the_url_shows_the_bound_port(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_adapters(cx, adapters(&[(1, "Ethernet", "192.168.1.5")]));

        // Discover a free port and keep it occupied, so the Host must fall
        // back to the next port upward on the first Start.
        let occupied = std::net::TcpListener::bind("0.0.0.0:0")
            .expect("the dummy listener holds a free preferred port");
        let preferred = occupied
            .local_addr()
            .expect("the dummy listener reports its address")
            .port();

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                .is_some_and(|label| label.starts_with("Ethernet ("))
        });

        // Focus the port field, clear it and type the occupied preferred port.
        let digits = preferred.to_string();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("port-field", cx);
            for _ in 0..5 {
                window.press("backspace", cx);
            }
            window.input(&digits, cx);
        })
        .unwrap();

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("port-field").label(),
                Some(digits.as_str()),
                "the port field shows the typed port"
            );
            assert_eq!(
                window.find("connection-url").label(),
                Some("Not running"),
                "typing a port does not rebind or start anything"
            );
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        // The URL reflects the actually bound port, which fell back from the
        // occupied preferred port, while the port field still shows it.
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });
        let (field_port, url_port) = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let url_port = window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .trim_start_matches("http://192.168.1.5:")
                    .to_string();
                let field_port = window
                    .find("port-field")
                    .label()
                    .expect("the port is shown")
                    .to_string();
                (field_port, url_port)
            })
            .unwrap();
        assert_eq!(
            field_port, digits,
            "the port field keeps the preferred port"
        );
        assert_ne!(
            url_port, field_port,
            "the URL shows the fallback port, not the occupied preferred port"
        );
        assert!(url_port.parse::<u16>().unwrap() > preferred);
        assert!(
            std::net::TcpStream::connect(("127.0.0.1", url_port.parse::<u16>().unwrap())).is_ok(),
            "the Host answers on the bound port shown in the URL"
        );

        // Stop, free the preferred port and start again: the next Start takes
        // the changed port, not the default.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Stopped));
        drop(occupied);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                == Some(format!("http://192.168.1.5:{preferred}"))
        });
    }

    #[gpui_kit::test]
    fn an_invalid_port_shows_an_error_and_a_valid_port_clears_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_adapters(cx, adapters(&[(1, "Ethernet", "192.168.1.5")]));

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                .is_some_and(|label| label.starts_with("Ethernet ("))
        });

        let retype = |cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, digits: &str| {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.click("port-field", cx);
                for _ in 0..5 {
                    window.press("backspace", cx);
                }
                window.input(digits, cx);
            })
            .unwrap();
        };

        // 0 is below the valid range: the error shows. The preferred port
        // keeps tracking the last valid draft, so the invalid one never
        // applies.
        retype(cx, window, "0");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("port-field").label(),
                Some("0"),
                "the draft stays in the field"
            );
            assert!(
                window.find("port-error").visible(),
                "a zero port shows the range error"
            );
        })
        .unwrap();

        // A valid port clears the error and becomes the preferred port.
        retype(cx, window, "8080");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("port-error").is_none(),
                "a valid port clears the error"
            );
        })
        .unwrap();
        assert_eq!(
            cx.read(|cx| shell.read(cx).preferred_port()),
            8080,
            "a valid port becomes the preferred port applied on the next Start"
        );
    }

    #[gpui_kit::test]
    fn the_connection_screen_renders_a_qr_of_the_shown_url_and_regenerates_it(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_adapters(
            cx,
            adapters(&[(1, "Ethernet", "192.168.1.5"), (5, "vEthernet", "10.0.0.2")]),
        );

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                .is_some_and(|label| label.starts_with("Ethernet ("))
        });

        // Stopped: the QR is unavailable beside "Not running", not drawn.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("connection-url").label(),
                Some("Not running"),
                "a stopped Host reads Not running"
            );
            assert!(
                window.try_find("connection-qr-code").is_none(),
                "the QR is hidden while stopped"
            );
            assert!(
                window.find("connection-qr-unavailable").visible(),
                "the card states the QR is unavailable while stopped"
            );
        })
        .unwrap();
        assert!(
            cx.read(|cx| shell.read(cx).rendered_qr().is_none()),
            "no QR encoding exists while stopped"
        );

        // Running: the drawn QR is a fresh encoding of exactly the shown URL.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });

        let shown_url = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let qr = window.find("connection-qr-code");
                assert!(qr.visible(), "the QR is visible while running");
                let bounds = qr.bounds();
                assert!(
                    bounds.size.width >= px(200.) && bounds.size.height >= px(200.),
                    "the QR card holds a scannable square, got {bounds:?}"
                );
                assert!(
                    window.try_find("connection-qr-unavailable").is_none(),
                    "the unavailable note is gone while running"
                );
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();

        let rendered = cx
            .read(|cx| shell.read(cx).rendered_qr().cloned())
            .expect("the running Connection screen rendered a QR");
        assert_eq!(
            rendered,
            qr::QrEncoding::encode(&shown_url).expect("the shown URL encodes to a QR"),
            "the drawn QR is a fresh encoding of the shown URL"
        );
        assert_eq!(
            rendered.payload(),
            shown_url,
            "the QR payload is exactly the shown URL"
        );

        // Changing the adapter recomposes the URL, so the QR regenerates.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("adapter-picker", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("adapter-option-5", cx);
        })
        .unwrap();
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://10.0.0.2:"))
        });

        let new_url = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();
        let regenerated = cx
            .read(|cx| shell.read(cx).rendered_qr().cloned())
            .expect("the changed URL re-rendered a QR");
        assert_eq!(
            regenerated,
            qr::QrEncoding::encode(&new_url).expect("the changed URL encodes to a QR"),
            "the QR follows the changed adapter's URL"
        );
        assert_eq!(regenerated.payload(), new_url);
        assert_ne!(
            regenerated, rendered,
            "the QR changed when the composed URL changed"
        );

        // Stopping hides the QR again.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Stopped));
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("connection-url").label(), Some("Not running"));
            assert!(window.try_find("connection-qr-code").is_none());
            assert!(window.find("connection-qr-unavailable").visible());
        })
        .unwrap();
        assert!(cx.read(|cx| shell.read(cx).rendered_qr().is_none()));
    }

    /// When the persisted preferred port is busy at Start, the URL shows the
    /// fallback port while the port field keeps the persisted preferred port,
    /// exactly as it will on the next launch (issue #45, #41).
    #[gpui_kit::test]
    fn a_busy_persisted_preferred_port_shows_the_fallback_in_the_url_but_keeps_the_field(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");

        // Hold a discovered port on every interface: the preferred port to
        // persist, kept busy through the Start.
        let occupied = std::net::TcpListener::bind("0.0.0.0:0")
            .expect("the dummy listener holds a free preferred port");
        let preferred = occupied
            .local_addr()
            .expect("the dummy listener reports its address")
            .port();

        {
            let runtime = test_runtime();
            let mut previous =
                Host::with_app_data(runtime.handle().clone(), app_data.path(), || {
                    Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
                });
            previous
                .set_preferred_port(Some(preferred))
                .expect("the preferred port should persist");
        }

        let shell_under_test = open_shell_window_with_app_data_and_adapters(
            cx,
            app_data.path(),
            adapters(&[(1, "Ethernet", "192.168.1.5")]),
        );
        cx.update_window(shell_under_test.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, shell_under_test.window, |window, _| {
            window
                .try_find("port-field")
                .and_then(|field| field.label().map(str::to_string))
                == Some(preferred.to_string())
        });

        cx.update_window(shell_under_test.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell_under_test.shell, |state| {
            matches!(state, ServerState::Running(_))
        });

        wait_for_window(cx, shell_under_test.window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });

        let (field_port, url_port) = cx
            .update_window(shell_under_test.window, |_, window, cx| {
                window.render_frame(cx);
                let field_port = window
                    .find("port-field")
                    .label()
                    .expect("the port is shown")
                    .to_string();
                let url_port = window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .trim_start_matches("http://192.168.1.5:")
                    .to_string();
                (field_port, url_port)
            })
            .unwrap();
        assert_eq!(
            field_port,
            preferred.to_string(),
            "the port field keeps the persisted preferred port"
        );
        assert_ne!(
            url_port, field_port,
            "the URL shows the fallback port, not the busy persisted preferred port"
        );

        drop(occupied);
    }

    /// A fresh launch loads the persisted preferred port and selected adapter
    /// from the settings store, re-resolving the adapter by its IPv4 identity
    /// rather than its position (issue #45).
    #[gpui_kit::test]
    fn a_launch_loads_the_persisted_port_and_adapter_from_the_settings_store(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let list = adapters(&[(1, "Ethernet", "192.168.1.5"), (5, "vEthernet", "10.0.0.2")]);

        // A previous launch stored a non-default port and the second adapter.
        {
            let runtime = test_runtime();
            let stored = list.clone();
            let mut previous =
                Host::with_app_data(runtime.handle().clone(), app_data.path(), move || {
                    Ok(stored.clone())
                });
            previous
                .set_preferred_port(Some(8080))
                .expect("the preferred port should persist");
            previous
                .set_selected_adapter(Some(std::net::Ipv4Addr::new(10, 0, 0, 2)))
                .expect("the selected adapter should persist");
        }

        let shell_under_test =
            open_shell_window_with_app_data_and_adapters(cx, app_data.path(), list);

        cx.update_window(shell_under_test.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, shell_under_test.window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("vEthernet (10.0.0.2)".to_string())
        });

        cx.update_window(shell_under_test.window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("port-field").label(),
                Some("8080"),
                "the port field opens with the persisted preferred port"
            );
            assert_eq!(
                window.find("adapter-picker").label(),
                Some("vEthernet (10.0.0.2)"),
                "the adapter picker re-selects the persisted adapter"
            );
        })
        .unwrap();

        assert_eq!(
            cx.read(|cx| shell_under_test.shell.read(cx).preferred_port()),
            8080,
            "the entity applies the persisted preferred port"
        );
        assert_eq!(
            cx.read(|cx| shell_under_test
                .shell
                .read(cx)
                .selected_adapter()
                .map(|adapter| adapter.ipv4)),
            Some(std::net::Ipv4Addr::new(10, 0, 0, 2)),
            "the entity selects the persisted adapter"
        );
    }

    /// A persisted adapter that no longer exists never breaks the screen: the
    /// selection falls back to the private-LAN default (issue #45, #42).
    #[gpui_kit::test]
    fn a_missing_persisted_adapter_falls_back_to_the_private_lan_default(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");

        // A previous launch stored an adapter that has since disappeared.
        {
            let runtime = test_runtime();
            let mut previous =
                Host::with_app_data(runtime.handle().clone(), app_data.path(), || {
                    Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
                });
            previous
                .set_selected_adapter(Some(std::net::Ipv4Addr::new(192, 168, 1, 99)))
                .expect("the selected adapter should persist");
        }

        let shell_under_test = open_shell_window_with_app_data_and_adapters(
            cx,
            app_data.path(),
            adapters(&[(1, "Ethernet", "192.168.1.5"), (5, "vEthernet", "10.0.0.2")]),
        );

        cx.update_window(shell_under_test.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, shell_under_test.window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("Ethernet (192.168.1.5)".to_string())
        });

        cx.update_window(shell_under_test.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("adapter-picker").label(),
                Some("Ethernet (192.168.1.5)"),
                "a gone persisted adapter falls back to the private-LAN default"
            );
        })
        .unwrap();

        assert_eq!(
            cx.read(|cx| shell_under_test
                .shell
                .read(cx)
                .selected_adapter()
                .map(|adapter| adapter.ipv4)),
            Some(std::net::Ipv4Addr::new(192, 168, 1, 5)),
            "the entity selects the private-LAN default"
        );
    }

    /// Choosing a port and an adapter and starting persists both; a relaunch
    /// over the same store shows them again, and deleting the store restores
    /// the defaults (issue #45).
    #[gpui_kit::test]
    fn choosing_a_port_and_adapter_persists_across_launches_and_deleting_the_store_restores_defaults(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let list = adapters(&[(1, "Ethernet", "192.168.1.5"), (5, "vEthernet", "10.0.0.2")]);

        // First launch: choose port 8080 and the second adapter, then Start.
        let first = open_shell_window_with_app_data_and_adapters(cx, app_data.path(), list.clone());
        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, first.window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("Ethernet (192.168.1.5)".to_string())
        });

        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("port-field", cx);
            for _ in 0..5 {
                window.press("backspace", cx);
            }
            window.input("8080", cx);
        })
        .unwrap();

        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("adapter-picker", cx);
        })
        .unwrap();
        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("adapter-option-5", cx);
        })
        .unwrap();
        wait_for_window(cx, first.window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("vEthernet (10.0.0.2)".to_string())
        });

        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &first.shell, |state| {
            matches!(state, ServerState::Running(_))
        });

        // Both values reached the store.
        {
            let runtime = test_runtime();
            let stored = list.clone();
            let reloaded =
                Host::with_app_data(runtime.handle().clone(), app_data.path(), move || {
                    Ok(stored.clone())
                });
            assert_eq!(
                reloaded.preferred_port(),
                Some(8080),
                "Start persists the chosen preferred port"
            );
            assert_eq!(
                reloaded.selected_adapter(),
                Some(std::net::Ipv4Addr::new(10, 0, 0, 2)),
                "choosing an adapter persists its IPv4 identity"
            );
        }

        // Stop the first launch so its port is released before the relaunch.
        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &first.shell, |state| {
            matches!(state, ServerState::Stopped)
        });

        // Relaunch over the same store: the screen opens with both values.
        let second =
            open_shell_window_with_app_data_and_adapters(cx, app_data.path(), list.clone());
        cx.update_window(second.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, second.window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("vEthernet (10.0.0.2)".to_string())
        });
        cx.update_window(second.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("port-field").label(),
                Some("8080"),
                "the relaunch shows the persisted preferred port"
            );
            assert_eq!(
                window.find("adapter-picker").label(),
                Some("vEthernet (10.0.0.2)"),
                "the relaunch shows the persisted adapter selected"
            );
        })
        .unwrap();

        // Deleting the store restores the defaults on the next launch.
        std::fs::remove_file(app_data.path().join("settings.json"))
            .expect("the settings file to dissolve");

        let third = open_shell_window_with_app_data_and_adapters(cx, app_data.path(), list);
        cx.update_window(third.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, third.window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("Ethernet (192.168.1.5)".to_string())
        });
        cx.update_window(third.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("port-field").label(),
                Some("45152"),
                "deleting the store restores the default preferred port"
            );
            assert_eq!(
                window.find("adapter-picker").label(),
                Some("Ethernet (192.168.1.5)"),
                "deleting the store restores the private-LAN default adapter"
            );
        })
        .unwrap();
    }

    /// Waits until the Connection screen's adapter picker has loaded, so the
    /// async control-face read behind it (including the password state) is done.
    fn wait_for_connection_loaded(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                .is_some_and(|label| label.starts_with("Ethernet ("))
        });
    }

    /// The password card starts unset; setting one through the inline form
    /// flips the Host's control face to `password_required` and the card to its
    /// set state (issue #60).
    #[gpui_kit::test]
    fn the_password_card_sets_a_password_and_flips_the_host_and_card_to_set(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let (shell_under_test, host) = open_shell_window_with_password_store(cx, app_data.path());
        let TestShell {
            window,
            shell: _,
            runtime,
            ..
        } = shell_under_test;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_connection_loaded(cx, window);

        // Unset: the card says so and offers only the Set action.
        assert!(!password_required(&runtime, &host));
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("password-status-pill").label(),
                Some(PASSWORD_UNSET_PILL),
                "a fresh Host shows the unset pill"
            );
            assert!(
                window.find("password-set-action").visible(),
                "the unset card offers Set password"
            );
            assert!(
                window.try_find("password-remove-action").is_none(),
                "the unset card has no Remove action"
            );
            assert!(
                window.try_find("password-form").is_none(),
                "the inline form starts closed"
            );
            window.click("password-set-action", cx);
        })
        .unwrap();

        // The inline set form opens with two empty fields.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert!(
                window.find("password-form").visible(),
                "Set password opens the inline form"
            );
            assert_eq!(
                window.find("password-enter-field").label(),
                Some(""),
                "the new-password field starts empty"
            );
            assert_eq!(
                window.find("password-confirm-field").label(),
                Some(""),
                "the confirm field starts empty"
            );
            window.click("password-enter-field", cx);
            window.input("correct horse", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("password-enter-field").label(),
                Some("correct horse"),
                "the typed draft stays in the field"
            );
            window.click("password-confirm-field", cx);
            window.input("correct horse", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("password-confirm-field").label(),
                Some("correct horse"),
                "the confirm field holds its draft"
            );
            window.click("password-submit", cx);
        })
        .unwrap();

        // The card flips to its set state, and the control face with it.
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("password-status-pill")
                .and_then(|pill| pill.label().map(str::to_string))
                == Some(PASSWORD_SET_PILL.to_string())
        });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("password-status-pill").label(),
                Some(PASSWORD_SET_PILL),
                "the card shows the set pill"
            );
            assert!(
                window.find("password-remove-action").visible(),
                "the set card offers Remove password"
            );
            assert!(
                window.try_find("password-set-action").is_none(),
                "the set card drops the Set action"
            );
            assert!(
                window.try_find("password-form").is_none(),
                "the inline form closed, so no field echoes the plaintext"
            );
        })
        .unwrap();
        assert!(
            password_required(&runtime, &host),
            "the control face reports password_required after the card set it"
        );

        // The store round-trips: a fresh headless Host over the same app-data
        // seeds the persisted hash and reports the same state, which is what
        // GET /api/host would show.
        {
            let runtime = test_runtime();
            let relaunched = Host::with_app_data(runtime.handle().clone(), app_data.path(), || {
                Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
            });
            assert!(
                relaunched.password_required(),
                "a headless Host over the same app-data reports the password"
            );
        }
    }

    /// The inline set form rejects an empty password and a mismatched confirm
    /// without touching the Host, and a corrected pair then sets it (issue #60).
    #[gpui_kit::test]
    fn a_mismatched_or_empty_password_keeps_the_card_unset_until_corrected(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let (shell_under_test, host) = open_shell_window_with_password_store(cx, app_data.path());
        let TestShell {
            window,
            shell: _,
            runtime,
            ..
        } = shell_under_test;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_connection_loaded(cx, window);

        // Open the form and submit it empty: the empty error shows and nothing
        // reaches the Host.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("password-set-action", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("password-submit", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("password-error").label(),
                Some(PASSWORD_EMPTY_ERROR),
                "an empty draft shows the empty error"
            );
            assert!(
                window.find("password-form").visible(),
                "the form stays open on the error"
            );
        })
        .unwrap();
        assert!(
            !password_required(&runtime, &host),
            "an empty submit never sets a password"
        );

        // A mismatched confirm: the mismatch error shows, still unset.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("password-enter-field", cx);
            window.input("one", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("password-confirm-field", cx);
            window.input("two", cx);
            window.click("password-submit", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("password-error").label(),
                Some(PASSWORD_MISMATCH_ERROR),
                "a mismatched confirm shows the mismatch error"
            );
        })
        .unwrap();
        assert!(
            !password_required(&runtime, &host),
            "a mismatch never sets a password"
        );

        // Correcting the confirm field clears the error and sets the password.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("password-confirm-field", cx);
            for _ in 0..3 {
                window.press("backspace", cx);
            }
            window.input("one", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("password-error").is_none(),
                "editing the fields clears the stale error"
            );
            window.click("password-submit", cx);
        })
        .unwrap();
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("password-status-pill")
                .and_then(|pill| pill.label().map(str::to_string))
                == Some(PASSWORD_SET_PILL.to_string())
        });
        assert!(
            password_required(&runtime, &host),
            "a corrected pair sets the password"
        );
    }

    /// Removing the password through the confirm step flips the card and the
    /// control face back to unset, and a relaunch over the same app-data still
    /// shows the unset state (the store round-trips, issue #60).
    #[gpui_kit::test]
    fn removing_a_password_flips_the_host_and_a_relaunch_shows_the_unset_state(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");

        // A previous launch stored a password, so the card opens set.
        {
            let runtime = test_runtime();
            let mut previous =
                Host::with_app_data(runtime.handle().clone(), app_data.path(), || {
                    Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
                });
            previous
                .set_password("hunter2")
                .expect("seeding the password should persist");
        }

        let (shell_under_test, host) = open_shell_window_with_password_store(cx, app_data.path());
        let TestShell {
            window,
            shell: _,
            runtime,
            ..
        } = shell_under_test;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_connection_loaded(cx, window);

        // The relaunch with a stored password shows the set state.
        assert!(password_required(&runtime, &host));
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("password-status-pill").label(),
                Some(PASSWORD_SET_PILL),
                "a relaunch over a stored password shows the set pill"
            );
            assert!(
                window.find("password-remove-action").visible(),
                "the set card offers Remove password"
            );
            window.click("password-remove-action", cx);
        })
        .unwrap();

        // The inline confirmation opens; Cancel keeps the password.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert!(
                window.find("password-remove-confirm").visible(),
                "Remove password opens the inline confirmation"
            );
            window.click("password-remove-cancel", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("password-status-pill").label(),
                Some(PASSWORD_SET_PILL),
                "Cancel keeps the password set"
            );
            assert!(
                window.try_find("password-remove-confirm").is_none(),
                "the confirmation closed on Cancel"
            );
            window.click("password-remove-action", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("password-remove-confirm-button", cx);
        })
        .unwrap();

        wait_for_window(cx, window, |window, _| {
            window
                .try_find("password-status-pill")
                .and_then(|pill| pill.label().map(str::to_string))
                == Some(PASSWORD_UNSET_PILL.to_string())
        });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("password-status-pill").label(),
                Some(PASSWORD_UNSET_PILL),
                "removing the password returns the card to its unset state"
            );
            assert!(
                window.find("password-set-action").visible(),
                "the unset card offers Set password again"
            );
        })
        .unwrap();
        assert!(
            !password_required(&runtime, &host),
            "the control face reports no password after the card removed it"
        );

        // The store round-trips: a headless Host over the same app-data is
        // unset, and a fresh window over it shows the unset card.
        {
            let runtime = test_runtime();
            let relaunched = Host::with_app_data(runtime.handle().clone(), app_data.path(), || {
                Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
            });
            assert!(
                !relaunched.password_required(),
                "a headless Host over the same app-data reports no password"
            );
        }

        let relaunched = open_shell_window_with_app_data(cx, app_data.path());
        cx.update_window(relaunched.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_connection_loaded(cx, relaunched.window);
        cx.update_window(relaunched.window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("password-status-pill").label(),
                Some(PASSWORD_UNSET_PILL),
                "a relaunch over the same app-data shows the unset state"
            );
            assert!(
                window.find("password-set-action").visible(),
                "the relaunched card offers Set password"
            );
        })
        .unwrap();
    }

    /// Reads the Host's current Pairing Token (issue #58) off its own runtime,
    /// for a non-async test thread (issue #61).
    fn runtime_pairing_token(
        runtime: &tokio::runtime::Runtime,
        host: &SharedHost,
    ) -> host_core::PairingToken {
        let host = Arc::clone(host);
        runtime
            .block_on(async move { host.lock().await.pairing_token() })
            .expect("a set password exposes a Pairing Token")
    }

    /// Sets a password through the Connection screen's inline form, which mints
    /// a Pairing Token on the control face (issues #60, #58, #61).
    fn set_password_through_the_card(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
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

    /// The Connection screen's QR payload: the address plus the control face's
    /// current Pairing Token when a password is set, and the address alone when
    /// no password is set (issue #61). Regenerate swaps the token, so the drawn
    /// QR re-renders with the new value and the old one dies host-side.
    #[gpui_kit::test]
    fn a_password_set_qr_carries_the_pairing_token_and_regenerate_swaps_it(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let (shell_under_test, host) = open_shell_window_with_password_store(cx, app_data.path());
        let TestShell {
            window,
            shell,
            runtime,
            ..
        } = shell_under_test;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_connection_loaded(cx, window);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });

        // No password yet: the QR is the bare URL, and the token controls are
        // absent (acceptance: "With no password set ... no Regenerate control
        // or expiry note shown").
        let bare_url = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();
        let bare = cx
            .read(|cx| shell.read(cx).rendered_qr().cloned())
            .expect("the running Connection screen rendered a QR");
        assert_eq!(
            bare.payload(),
            bare_url,
            "without a password the QR stays the bare URL"
        );
        assert!(
            !bare.payload().contains("pair_token="),
            "no token is appended without a password"
        );
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("qr-regenerate").is_none(),
                "no Regenerate control without a password"
            );
            assert!(
                window.try_find("qr-expiry-note").is_none(),
                "no single-use expiry note without a password"
            );
        })
        .unwrap();

        // Setting a password mints the Pairing Token the QR must carry.
        set_password_through_the_card(cx, window);
        let first = runtime_pairing_token(&runtime, &host);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        let shown_url = cx
            .update_window(window, |_, window, _| {
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();
        let password_payload = cx
            .read(|cx| shell.read(cx).rendered_qr().cloned())
            .expect("the QR is drawn");
        assert_eq!(
            password_payload.payload(),
            format!("{shown_url}?pair_token={}", first.token),
            "the QR encodes the address plus the control face's current token"
        );
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.find("qr-regenerate").visible(),
                "a password shows the Regenerate control"
            );
            assert_eq!(
                window.find("qr-expiry-note").label(),
                Some(QR_EXPIRY_NOTE),
                "a password shows the single-use expiry note"
            );
        })
        .unwrap();

        let old_payload = password_payload.payload().to_string();

        // Regenerate: the control face mints a new token, invalidating the old
        // one, and the QR re-renders with it.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("qr-regenerate", cx);
        })
        .unwrap();
        let probe = shell.clone();
        let waiting_for = old_payload.clone();
        wait_for_window(cx, window, move |window, cx| {
            window.render_frame(cx);
            probe
                .read(cx)
                .rendered_qr()
                .map(|qr| qr.payload().to_string())
                != Some(waiting_for.clone())
        });

        let second = runtime_pairing_token(&runtime, &host);
        assert_ne!(
            first.token, second.token,
            "Regenerate replaces the Pairing Token"
        );
        let regenerated = cx
            .read(|cx| shell.read(cx).rendered_qr().cloned())
            .expect("Regenerate re-rendered the QR");
        assert_eq!(
            regenerated.payload(),
            format!("{shown_url}?pair_token={}", second.token),
            "the QR carries the newly regenerated token"
        );
        assert_ne!(
            regenerated.payload(),
            old_payload,
            "the old token is no longer in the QR"
        );
    }

    /// Without a password the QR stays the bare URL and the token-only controls
    /// (Regenerate and the single-use expiry note) are not shown (issue #61).
    #[gpui_kit::test]
    fn without_a_password_the_qr_stays_bare_and_shows_no_token_controls(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_adapters(cx, adapters(&[(1, "Ethernet", "192.168.1.5")]));

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_connection_loaded(cx, window);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });

        let shown_url = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();
        let rendered = cx
            .read(|cx| shell.read(cx).rendered_qr().cloned())
            .expect("the running Connection screen rendered a QR");
        assert_eq!(
            rendered.payload(),
            shown_url,
            "without a password the QR is the bare URL"
        );
        assert!(
            !rendered.payload().contains("pair_token="),
            "without a password no token is appended"
        );

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("qr-regenerate").is_none(),
                "no Regenerate control without a password"
            );
            assert!(
                window.try_find("qr-expiry-note").is_none(),
                "no single-use expiry note without a password"
            );
        })
        .unwrap();
    }

    /// The sidebar's security summary line reads the observed Approval state
    /// (issue #84): a fresh Host starts with Approval on, and a flip moves the
    /// line and the Toggle together on the next observation round-trip. The
    /// Toggle's on/off state is assertable headlessly in both states. The
    /// observation loop runs on the GPUI test clock, so the waits advance the
    /// clock (`wait_for`) instead of sleeping in real time.
    #[gpui_kit::test]
    async fn the_security_summary_shows_the_observed_approval_state(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, _host) = open_shell_window_with_host(cx);
        let TestShell { window, .. } = shell_under_test;

        // A fresh Host: Approval on, so the line and the Toggle say so.
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.find("security-summary").label() == Some(SECURITY_SUMMARY_ON)
        })
        .await;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("approval-toggle").checked(),
                Some(true),
                "with Approval on the Toggle shows on"
            );
        })
        .unwrap();

        // One flip: the line and the Toggle follow on the next poll round.
        click_approval_toggle(cx, window);
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.find("security-summary").label() == Some(SECURITY_SUMMARY_OFF)
        })
        .await;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("approval-toggle").checked(),
                Some(false),
                "with Approval off the Toggle shows off"
            );
        })
        .unwrap();

        // And back: a second flip restores Approval on.
        click_approval_toggle(cx, window);
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.find("security-summary").label() == Some(SECURITY_SUMMARY_ON)
        })
        .await;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("approval-toggle").checked(),
                Some(true),
                "a second flip shows the Toggle on again"
            );
        })
        .unwrap();
    }

    /// Flipping the Approval Toggle changes `approval_required` on the control
    /// face, and `GET /api/host` — the Web Client's view of the network face —
    /// reports the same value; flipping it back restores Approval on on every
    /// face (issue #84).
    #[gpui_kit::test]
    async fn toggling_approval_flips_the_control_face_and_the_http_face_agrees(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

        // Start, so the network face has a URL to answer on.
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

        // A fresh Host starts with Approval on: both faces agree.
        assert!(approval_required(&runtime, &host));
        assert!(http_approval_required(&runtime, &url));

        // One flip: the security summary follows on the next observation
        // round-trip, and the control face and the HTTP face report it off.
        click_approval_toggle(cx, window);
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.find("security-summary").label() == Some(SECURITY_SUMMARY_OFF)
        })
        .await;
        assert!(!approval_required(&runtime, &host));
        assert!(!http_approval_required(&runtime, &url));

        // And back: a second flip restores Approval on on every face.
        click_approval_toggle(cx, window);
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.find("security-summary").label() == Some(SECURITY_SUMMARY_ON)
        })
        .await;
        assert!(approval_required(&runtime, &host));
        assert!(http_approval_required(&runtime, &url));
    }

    /// With Approval on, a Web Client `POST /api/pair` against the running Host
    /// is held and observed: the Shell's pending list carries the request's
    /// browser family, remote address and `asked_ms` — the control face's own
    /// timestamp, not a window guess (issue #84).
    #[gpui_kit::test]
    async fn an_approval_on_pair_request_appears_in_the_observed_pending_list(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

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

        // The Host holds the request and reports 202 pending_approval with its
        // id (docs/host-api.md §4.2).
        let pair = post_pair(&runtime, &url);
        assert_eq!(pair.status, 202, "Approval is on, so the pair is held");
        assert_eq!(pair.body["status"], "pending_approval");
        let request_id = pair.body["pairing_request_id"]
            .as_str()
            .expect("the pending Pairing request carries its id")
            .to_string();

        // The observation poll carries it into the Shell's pending list within
        // the poll interval.
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            shell.read(cx).pending_pairing_requests().len() == 1
        })
        .await;

        let observed = cx.read(|cx| shell.read(cx).pending_pairing_requests()[0].clone());
        assert_eq!(observed.pairing_request_id, request_id);
        assert_eq!(
            observed.browser, "Chrome",
            "the Web Client's browser family"
        );
        assert!(
            observed.remote_addr.starts_with("127.0.0.1:"),
            "the request came from loopback: {}",
            observed.remote_addr
        );

        // `asked_ms` is the control face's own timestamp for the held request.
        let control_asked_ms = {
            let host = Arc::clone(&host);
            runtime
                .block_on(async move { host.lock().await.pending_pairing_requests()[0].asked_ms })
        };
        assert_eq!(observed.asked_ms, control_asked_ms);
    }

    /// With Approval off, a Pairing request is admitted directly: the Host
    /// answers 200 approved with a session cookie, and the request never shows
    /// up in the observed pending list (issue #84).
    #[gpui_kit::test]
    async fn with_approval_off_a_pair_is_admitted_and_never_observed_pending(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

        // The first observation lands (Approval defaults on); one flip turns it
        // off through the window.
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.find("security-summary").label() == Some(SECURITY_SUMMARY_ON)
        })
        .await;
        click_approval_toggle(cx, window);
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.find("security-summary").label() == Some(SECURITY_SUMMARY_OFF)
        })
        .await;
        assert!(!approval_required(&runtime, &host));

        // Start, then pair as a Web Client: admitted at once.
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
        assert_eq!(pair.body["status"], "approved");
        assert!(
            pair.cookie.is_some(),
            "an admitted pair sets a session cookie"
        );

        // It never enters the observed pending list, across poll rounds.
        past_poll_rounds(cx, 3).await;
        assert!(
            cx.read(|cx| shell.read(cx).pending_pairing_requests().is_empty()),
            "an admitted pair must never show up in the observed pending list"
        );
    }

    /// After Stop, the observed pending list is empty — immediately, and on the
    /// poll rounds that keep running against the stopped Host (issue #84).
    #[gpui_kit::test]
    async fn stopping_clears_the_observed_pending_list(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, _host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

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

        // Hold one Pairing request on the Approval path, and observe it.
        let pair = post_pair(&runtime, &url);
        assert_eq!(pair.status, 202, "Approval is on, so the pair is held");
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            !shell.read(cx).pending_pairing_requests().is_empty()
        })
        .await;

        // Stop: the run's Pairing requests clear with the Host's run.
        click_server_toggle(cx, window);
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Stopped));
        assert!(
            cx.read(|cx| shell.read(cx).pending_pairing_requests().is_empty()),
            "Stop clears the observed pending list"
        );

        // And they stay empty while the poll keeps running against the stopped
        // Host.
        past_poll_rounds(cx, 2).await;
        assert!(
            cx.read(|cx| shell.read(cx).pending_pairing_requests().is_empty()),
            "the poll must not bring a cleared request back"
        );
    }

    /// The `POST /api/pair` helper's poll counterpart (docs/host-api.md §4.3):
    /// `GET /api/pair/{id}` as the Web Client's page issues it, off the Host's
    /// own runtime.
    fn poll_pair(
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
    fn connected_devices(runtime: &tokio::runtime::Runtime, host: &SharedHost) -> Vec<String> {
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

    /// Drives the GPUI executor until the Approval dialog shows the oldest
    /// pending Pairing request, so the observation round-trip between an HTTP
    /// pair request and the window stays out of the test's own timing. The
    /// returned snapshot is the dialog as that wait's last frame rendered it.
    async fn wait_for_approval_dialog(
        cx: &mut TestAppContext,
        window: gpui_kit::AnyWindowHandle,
    ) -> gpui_kit::test::ElementSnapshot {
        let mut dialog = None;
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            dialog = window.try_find("approval-dialog");
            dialog.is_some()
        })
        .await;
        dialog.expect("the dialog was found in the wait above")
    }

    /// Drives the GPUI executor until the Approval dialog is gone.
    async fn wait_for_approval_dialog_gone(
        cx: &mut TestAppContext,
        window: gpui_kit::AnyWindowHandle,
    ) {
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.try_find("approval-dialog").is_none()
        })
        .await;
    }

    /// The Approval dialog, driven end to end (issue #85): with Approval on and
    /// the server running, an HTTP `POST /api/pair` makes the modal appear with
    /// the Device name, browser, address and asked-at time per the design spec
    /// (`docs/design/README.md`, "Approval dialog").
    #[gpui_kit::test]
    async fn an_approval_on_pair_request_opens_the_dialog_with_the_design_details(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, _host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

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
        assert_eq!(pair.status, 202, "Approval is on, so the pair is held");

        let dialog = wait_for_approval_dialog(cx, window).await;
        let request = cx.read(|cx| shell.read(cx).pending_pairing_requests()[0].clone());
        let display_name = request.display_name.clone();
        let browser = request.browser.clone();
        let remote_addr = request.remote_addr.clone();
        let asked = rendered_asked(request.asked_ms);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("approval-dialog-title").label(),
                Some(format!("{display_name} wants to join").as_str()),
                "the title names the Device-to-be"
            );
            assert_eq!(
                window.find("approval-dialog-subtitle").label(),
                Some(APPROVAL_SUBTITLE),
                "the subtitle says the Host user decides"
            );
            assert_eq!(
                window.find("approval-detail-device").label(),
                Some(display_name.as_str()),
                "the details box names the Device"
            );
            assert_eq!(
                window.find("approval-detail-app").label(),
                Some(browser.as_str()),
                "the details box names the browser as the App"
            );
            assert_eq!(
                window.find("approval-detail-address").label(),
                Some(remote_addr.as_str()),
                "the details box shows the remote address"
            );
            assert_eq!(
                window.find("approval-detail-asked").label(),
                Some(asked.as_str()),
                "the asked time renders through the design's Just-now rule"
            );
            assert_eq!(
                window.find("approval-warning").label(),
                Some(APPROVAL_WARNING),
                "the warning InlineBanner carries the design's warning"
            );
            assert_eq!(dialog.bounds().size.width, px(APPROVAL_DIALOG_WIDTH));
        })
        .unwrap();
    }

    /// The warning InlineBanner shares the details card's edges: it spans the
    /// dialog's content width instead of sizing to its message and crossing
    /// the dialog's border (docs/design/README.md, "Approval dialog").
    #[gpui_kit::test]
    async fn the_approval_warning_banner_spans_the_dialog_content_width(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, _host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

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

        post_pair(&runtime, &url);
        wait_for_approval_dialog(cx, window).await;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let dialog = window.find("approval-dialog").bounds();
            let details = window.find("approval-details").bounds();
            let warning = window.find("approval-warning").bounds();
            assert_eq!(
                warning.origin.x, details.origin.x,
                "the warning starts at the details card's left edge"
            );
            assert_eq!(
                warning.origin.x + warning.size.width,
                details.origin.x + details.size.width,
                "the warning spans the details card's width"
            );
            assert!(
                warning.origin.x + warning.size.width <= dialog.origin.x + dialog.size.width,
                "the warning stays inside the dialog's right edge"
            );
        })
        .unwrap();
    }

    /// Clicking Approve resolves the request through the control face: the
    /// Device gains a Session, and the Web Client's poll returns approved with
    /// a cookie. The dialog dismisses once the observation sees the resolution
    /// (issue #85).
    #[gpui_kit::test]
    async fn approving_the_dialog_admits_the_device_and_dismisses(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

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
        assert_eq!(pair.status, 202);
        wait_for_approval_dialog(cx, window).await;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("approval-approve", cx);
        })
        .unwrap();

        cx.wait_for(window, Duration::from_secs(5), |_, _cx| {
            !connected_devices(&runtime, &host).is_empty()
        })
        .await;
        let device_name = connected_devices(&runtime, &host)
            .into_iter()
            .next()
            .expect("the approved Device is connected");

        let request_id = pair.body["pairing_request_id"]
            .as_str()
            .expect("the pending Pairing request carries its id")
            .to_string();
        let polled = poll_pair(&runtime, &url, &request_id);
        assert_eq!(polled.status, 200, "the held request resolved approved");
        assert_eq!(polled.body["status"], "approved");
        assert_eq!(
            polled.body["device"]["display_name"], device_name,
            "the approved poll names the connected Device"
        );
        assert!(
            polled.cookie.is_some(),
            "the approved poll sets the Session cookie"
        );

        wait_for_approval_dialog_gone(cx, window).await;
    }

    /// Clicking Deny resolves the request as denied: no Device gains a Session,
    /// the Web Client's poll returns denied with no cookie, and the dialog
    /// dismisses (issue #85).
    #[gpui_kit::test]
    async fn denying_the_dialog_leaves_no_session_and_dismisses(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, _host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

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
        assert_eq!(pair.status, 202);
        wait_for_approval_dialog(cx, window).await;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("approval-deny", cx);
        })
        .unwrap();

        wait_for_approval_dialog_gone(cx, window).await;

        let request_id = pair.body["pairing_request_id"]
            .as_str()
            .expect("the pending Pairing request carries its id")
            .to_string();
        let polled = poll_pair(&runtime, &url, &request_id);
        assert_eq!(
            polled.status, 200,
            "denial is a resolved status, not an error"
        );
        assert_eq!(polled.body["status"], "denied");
        assert!(
            polled.cookie.is_none(),
            "a denial never sets a Session cookie"
        );
        assert!(
            connected_devices(&runtime, &_host).is_empty(),
            "a denied Device gains no Session"
        );
    }

    /// Several pending requests show one at a time, oldest first (issue #85):
    /// the first request fills the dialog, Deny dismisses it, and the next
    /// request's dialog appears — clicking its Approve admits only that one.
    #[gpui_kit::test]
    async fn several_pending_requests_show_one_at_a_time_oldest_first(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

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

        // Two held requests in arrival order.
        let first = post_pair(&runtime, &url);
        let second = post_pair(&runtime, &url);
        assert_eq!(first.status, 202);
        assert_eq!(second.status, 202);

        // The first (oldest) request fills the dialog first.
        wait_for_approval_dialog(cx, window).await;
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            shell.read(cx).pending_pairing_requests()[0].pairing_request_id
                == first.body["pairing_request_id"]
        })
        .await;
        let oldest = cx.read(|cx| {
            shell.read(cx).pending_pairing_requests()[0]
                .display_name
                .clone()
        });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("approval-dialog-title").label(),
                Some(format!("{oldest} wants to join").as_str()),
                "the oldest pending request fills the dialog"
            );
        })
        .unwrap();

        // Deny: the first resolves and the second request's dialog appears. The
        // second can replace the first within one poll round without a
        // dialog-free frame in between, so the wait is on the pending list and
        // the dialog's title, not on an empty shell.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("approval-deny", cx);
        })
        .unwrap();
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            shell.read(cx).pending_pairing_requests().len() == 1
        })
        .await;
        let _dialog = wait_for_approval_dialog(cx, window).await;
        let remaining = cx.read(|cx| {
            shell.read(cx).pending_pairing_requests()[0]
                .display_name
                .clone()
        });
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("approval-dialog-title").label(),
                Some(format!("{remaining} wants to join").as_str()),
                "the next pending request's dialog appears after the first resolves"
            );
        })
        .unwrap();

        // Approve the second: it becomes the one admitted Device.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("approval-approve", cx);
        })
        .unwrap();
        cx.wait_for(window, Duration::from_secs(5), |_, _cx| {
            connected_devices(&runtime, &host)
                .first()
                .map(|name| *name == remaining)
                .unwrap_or(false)
        })
        .await;
        wait_for_approval_dialog_gone(cx, window).await;
    }

    /// A request resolved elsewhere — the Web Client's expiry in the test —
    /// dismisses the dialog on the next observation round (issue #85). The
    /// expiry is shortened through the control face's `set_pairing_expiry_ms`.
    #[gpui_kit::test]
    async fn a_request_that_expires_elsewhere_dismisses_the_dialog(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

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

        // Shorten the expiry before the request is held, then pair: the dialog
        // appears while the request is still pending, and the held request
        // expires underneath it. The expiry stays above one observation round
        // so the poll actually sees the pending request before it lapses.
        {
            let host = Arc::clone(&host);
            runtime.block_on(async move { host.lock().await.set_pairing_expiry_ms(1_000) });
        }
        let paired_at = Instant::now();
        let pair = post_pair(&runtime, &url);
        assert_eq!(pair.status, 202);
        wait_for_approval_dialog(cx, window).await;

        // Past the shortened expiry: the control face no longer offers the
        // request, and the client's poll reports `expired`.
        let waited = Instant::now().saturating_duration_since(paired_at);
        if waited < Duration::from_millis(1_400) {
            std::thread::sleep(Duration::from_millis(1_400) - waited);
        }
        let request_id = pair.body["pairing_request_id"]
            .as_str()
            .expect("the pending Pairing request carries its id")
            .to_string();
        let polled = poll_pair(&runtime, &url, &request_id);
        assert_eq!(
            polled.body["status"], "expired",
            "the shortened expiry fired"
        );

        wait_for_approval_dialog_gone(cx, window).await;
        assert!(
            connected_devices(&runtime, &host).is_empty(),
            "an expired request never gained a Session"
        );
    }

    /// With Approval off (the #84 toggle), a pair request is admitted directly:
    /// no dialog appears, across poll rounds (issue #85).
    #[gpui_kit::test]
    async fn with_approval_off_a_pair_request_shows_no_dialog(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, _host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

        // The first observation lands (Approval defaults on); one flip turns it
        // off through the window.
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.find("security-summary").label() == Some(SECURITY_SUMMARY_ON)
        })
        .await;
        click_approval_toggle(cx, window);
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.find("security-summary").label() == Some(SECURITY_SUMMARY_OFF)
        })
        .await;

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
        assert!(
            pair.cookie.is_some(),
            "an admitted pair sets a session cookie"
        );

        past_poll_rounds(cx, 3).await;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("approval-dialog").is_none(),
                "no dialog for an admitted pair"
            );
        })
        .unwrap();
    }

    /// The dialog is a modal over the running window: a 60% scrim covers the
    /// whole shell with the 440 px dialog centered on it (issue #85).
    #[gpui_kit::test]
    async fn the_dialog_is_a_440px_modal_over_a_full_window_scrim(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, _host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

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
        post_pair(&runtime, &url);
        wait_for_approval_dialog(cx, window).await;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            let scrim = window.find("approval-dialog-scrim").bounds();
            assert_eq!(
                scrim.size.width,
                px(WINDOW_WIDTH),
                "the scrim covers the width"
            );
            assert_eq!(
                scrim.size.height,
                px(WINDOW_HEIGHT),
                "the scrim covers the height"
            );
            assert_eq!(
                scrim.origin,
                gpui_kit::point(px(0.), px(0.)),
                "the scrim starts at the corner"
            );

            let dialog = window.find("approval-dialog").bounds();
            assert_eq!(
                dialog.size.width,
                px(APPROVAL_DIALOG_WIDTH),
                "the dialog is 440 px wide"
            );
            assert!(
                (dialog.origin.x - (scrim.size.width - dialog.size.width) / 2.).abs() < px(1.),
                "the dialog is centered horizontally (origin x {})",
                dialog.origin.x
            );
            assert!(
                (dialog.origin.y - (scrim.size.height - dialog.size.height) / 2.).abs() < px(1.),
                "the dialog is centered vertically (origin y {})",
                dialog.origin.y
            );
            assert!(
                window.find("approval-phone-badge").visible(),
                "the phone icon sits in its accent circle"
            );
        })
        .unwrap();
    }

    /// Clicking Settings switches the main area to the Settings screen and
    /// marks that NavItem selected; the Connection NavItem loses selection
    /// (issue #81).
    #[gpui_kit::test]
    fn clicking_settings_switches_the_main_area_and_selects_the_item(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let TestShell { window, .. } = open_shell_window(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("settings-screen").is_none(),
                "Explorer is the default screen"
            );
            window.click("nav-settings", cx);
            window.render_frame(cx);

            assert_eq!(
                window.find("nav-settings").selected(),
                Some(true),
                "clicking Settings selects it"
            );
            assert_eq!(
                window.find("nav-explorer").selected(),
                Some(false),
                "Explorer is no longer selected"
            );
            assert!(
                window.find("settings-screen").visible(),
                "the main area switches to the Settings screen"
            );
            assert!(
                window.try_find("explorer-placeholder").is_none(),
                "the Explorer placeholder is gone"
            );
            assert!(
                window.try_find("connection-screen").is_none(),
                "the Connection screen is not shown"
            );
        })
        .unwrap();
    }

    /// A fresh Host has no Shared Folders: the card renders its empty state
    /// with the Add folder… action, and nothing breaks (issue #81).
    #[gpui_kit::test]
    fn the_settings_screen_shows_the_empty_shared_folders_state(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let TestShell { window, shell, .. } = open_shell_window(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
            window.render_frame(cx);

            assert_eq!(window.find("settings-title").label(), Some(SETTINGS_TITLE));
            assert!(
                window.find("shared-folders-card").visible(),
                "the Shared Folders card is on the Settings screen"
            );
            assert!(
                window.find("shared-folders-empty").visible(),
                "a fresh Host shows the empty state"
            );
            assert_eq!(
                window.find("shared-folders-empty").label(),
                Some(SHARED_FOLDERS_EMPTY)
            );
            assert!(
                window.try_find("shared-folders-list").is_none(),
                "no rows render for an empty list"
            );
            assert_eq!(
                window.find("shared-folders-add").label(),
                Some(ADD_FOLDER_ACTION),
                "the card offers Add folder…"
            );
        })
        .unwrap();

        assert!(
            cx.read(|cx| shell.read(cx).shared_folders().is_empty()),
            "the entity holds no Shared Folder yet"
        );
    }

    /// The headless end-to-end drive of the Shared Folders card (issue #81):
    /// Add folder… through the injected picker adds the folder on the control
    /// face and a row appears with its canonical path; picking the same folder
    /// again is a no-op; a cancelled pick changes nothing; Remove drops the
    /// row and the control face no longer lists the folder.
    #[gpui_kit::test]
    async fn the_shared_folders_card_adds_duplicates_cancels_and_removes(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let first = TempDir::new().expect("the first picked folder should exist");
        let second = TempDir::new().expect("the second picked folder should exist");

        // The picker answers from a script: the first pick, the same pick
        // again (a duplicate), a cancelled pick, then the second folder.
        let script =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
                Some(first.path().to_path_buf()),
                Some(first.path().to_path_buf()),
                None,
                Some(second.path().to_path_buf()),
            ])));
        let scripted = std::sync::Arc::clone(&script);
        let picker: Box<dyn folder_picker::FolderPicker> = Box::new(move || {
            scripted
                .lock()
                .expect("the picker script lock")
                .pop_front()
                .expect("the script has an answer for every pick")
        });

        let (shell_under_test, host) = open_shell_window_with_picker(cx, app_data.path(), picker);
        let TestShell {
            window,
            shell: _,
            runtime,
            _app_data: _,
        } = shell_under_test;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
        })
        .unwrap();
        wait_for_settings_loaded(cx, window).await;

        // Add: the row appears with the canonical path, and the control face
        // lists the folder.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("shared-folders-add", cx);
        })
        .unwrap();
        let first_canonical = dunce::canonicalize(first.path()).expect("the first folder exists");
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window
                .try_find("shared-folder-row-0")
                .and_then(|row| row.visible().then_some(()))
                .is_some()
        })
        .await;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("shared-folder-path-0").label(),
                Some(first_canonical.to_string_lossy().as_ref()),
                "the row shows the canonical path"
            );
            assert!(
                window.find("shared-folder-remove-0").visible(),
                "the row is removable"
            );
        })
        .unwrap();
        assert_eq!(
            runtime_shared_folders(&runtime, &host),
            vec![first_canonical.clone()],
            "the control face lists the added folder"
        );

        // A duplicate pick is a no-op: still one row, one Shared Folder.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("shared-folders-add", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("shared-folder-row-1").is_none(),
                "a duplicate pick adds no row"
            );
            assert!(window.find("shared-folder-row-0").visible());
        })
        .unwrap();
        assert_eq!(
            runtime_shared_folders(&runtime, &host),
            vec![first_canonical.clone()],
            "a duplicate pick leaves the control face unchanged"
        );

        // A cancelled pick changes nothing.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("shared-folders-add", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("shared-folder-row-1").is_none(),
                "a cancelled pick adds no row"
            );
            assert!(
                window.find("shared-folder-row-0").visible(),
                "the existing row stays"
            );
        })
        .unwrap();
        assert_eq!(
            runtime_shared_folders(&runtime, &host),
            vec![first_canonical.clone()],
            "a cancelled pick leaves the control face unchanged"
        );

        // Remove: the row goes and the control face no longer lists it.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("shared-folder-remove-0", cx);
        })
        .unwrap();
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.try_find("shared-folder-row-0").is_none()
        })
        .await;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.find("shared-folders-empty").visible(),
                "removing the last folder returns to the empty state"
            );
        })
        .unwrap();
        assert!(
            runtime_shared_folders(&runtime, &host).is_empty(),
            "the control face no longer lists the removed folder"
        );

        // The scripted second folder still adds after the removal, so the
        // empty-to-one transition works both ways.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("shared-folders-add", cx);
        })
        .unwrap();
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window
                .try_find("shared-folder-row-0")
                .and_then(|row| row.visible().then_some(()))
                .is_some()
        })
        .await;
        let second_canonical =
            dunce::canonicalize(second.path()).expect("the second folder exists");
        assert_eq!(
            runtime_shared_folders(&runtime, &host),
            vec![second_canonical],
            "the second folder is the only Shared Folder now"
        );
    }

    /// Shared Folders round-trip through the #50 store: a relaunch over the
    /// same app-data directory shows the same folders, and deleting the store
    /// restores the empty default (issue #81).
    #[gpui_kit::test]
    async fn shared_folders_persist_across_relaunch_and_deleting_the_store_restores_empty(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let picked = TempDir::new().expect("the picked folder should exist");

        // First launch: add one folder through the card.
        let first_path = picked.path().to_path_buf();
        let picker: Box<dyn folder_picker::FolderPicker> =
            Box::new(move || Some(first_path.clone()));
        let first = open_shell_window_with_picker(cx, app_data.path(), picker).0;
        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
        })
        .unwrap();
        wait_for_settings_loaded(cx, first.window).await;
        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("shared-folders-add", cx);
        })
        .unwrap();
        cx.wait_for(first.window, Duration::from_secs(5), |window, _| {
            window
                .try_find("shared-folder-row-0")
                .and_then(|row| row.visible().then_some(()))
                .is_some()
        })
        .await;

        // The store holds the folder: a fresh Host over the same app-data
        // loads it, which is what a relaunch of the window does.
        let canonical = dunce::canonicalize(picked.path()).expect("the picked folder exists");
        {
            let runtime = test_runtime();
            let reloaded = Host::with_app_data(runtime.handle().clone(), app_data.path(), || {
                Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
            });
            assert_eq!(
                reloaded.shared_folders(),
                vec![canonical.clone()],
                "the add persisted to the store"
            );
        }

        // Relaunch the window over the same store: the same row shows.
        let relaunch: Box<dyn folder_picker::FolderPicker> = Box::new(|| None);
        let second = open_shell_window_with_picker(cx, app_data.path(), relaunch).0;
        cx.update_window(second.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
        })
        .unwrap();
        wait_for_settings_loaded(cx, second.window).await;
        cx.wait_for(second.window, Duration::from_secs(5), |window, _| {
            window
                .try_find("shared-folder-path-0")
                .and_then(|path| path.label().map(str::to_string))
                == Some(canonical.to_string_lossy().into_owned())
        })
        .await;

        // Deleting the store restores the empty default on the next launch.
        std::fs::remove_file(app_data.path().join("settings.json"))
            .expect("the settings file to dissolve");
        let third = open_shell_window_with_picker(cx, app_data.path(), Box::new(|| None)).0;
        cx.update_window(third.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
        })
        .unwrap();
        wait_for_settings_loaded(cx, third.window).await;
        cx.update_window(third.window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.find("shared-folders-empty").visible(),
                "deleting the store restores the empty default"
            );
            assert!(window.try_find("shared-folder-row-0").is_none());
        })
        .unwrap();
    }

    /// Waits until the Settings screen's async load has landed. An empty
    /// list renders no row, so the wait is on the screen itself plus a settled
    /// executor; the row-level waits in the tests handle the loaded list.
    async fn wait_for_settings_loaded(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.find("settings-screen").visible()
        })
        .await;
        cx.run_until_parked();
    }

    /// The Settings screen's two remaining cards (issue #82): the Receive
    /// Folder card defaults to `<first Shared Folder>\Received` while no
    /// choice is stored, shows an unset state with neither, and its Browse…
    /// action drives the #80 picker seam; the Transfers card shows the
    /// store's limit (default 3) and rejects a draft below 1 like the port
    /// field rejects an invalid port.
    ///
    /// The Shared Folders card comes first (issue #81); the General card
    /// (#83) sits below these once its ticket lands.
    #[gpui_kit::test]
    fn the_settings_screen_shows_the_unset_receive_folder_and_the_default_concurrency(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, _host) = open_shell_window_with_host(cx);
        let TestShell { window, .. } = shell_under_test;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
            window.render_frame(cx);

            assert!(
                window.find("receive-folder-card").visible(),
                "the Receive Folder card is on the Settings screen"
            );
            assert!(
                window.find("receive-folder-unset").visible(),
                "with no Shared Folder and no choice the card shows its unset state"
            );
            assert!(
                window.try_find("receive-folder-field").is_none(),
                "no Receive Folder field renders while the folder is unset"
            );
            assert_eq!(
                window.find("receive-folder-unset").label(),
                Some(RECEIVE_FOLDER_UNSET)
            );
            assert_eq!(
                window.find("receive-folder-browse").label(),
                Some(RECEIVE_FOLDER_BROWSE),
                "the card offers Browse…"
            );
            assert!(
                window.find("concurrency-card").visible(),
                "the Transfers card is on the Settings screen"
            );
            assert_eq!(
                window.find("transfers-title").label(),
                Some(TRANSFERS_TITLE),
                "the card carries the design's Settings section name"
            );
            assert_eq!(
                window.find("concurrency-field").label(),
                Some("3"),
                "the concurrency control shows the default limit 3"
            );
            assert!(
                window.try_find("concurrency-error").is_none(),
                "a fresh screen shows no concurrency error"
            );
        })
        .unwrap();
    }

    /// A folder on the Host: a fresh temporary directory with a named
    /// subfolder, the shape the settings tests need for Shared Folders and
    /// Receive Folder picks (issue #82).
    fn temp_subfolder(name: &str) -> (TempDir, PathBuf) {
        let base = TempDir::new().expect("the temporary folder root should exist");
        let folder = base.path().join(name);
        std::fs::create_dir(&folder).expect("the folder should be created");
        (base, folder)
    }

    /// Seeds the store behind `app_data` with one Shared Folder, as a
    /// previous launch would have (issue #82).
    fn seed_shared_folder(app_data: &Path, folder: &Path) {
        let runtime = test_runtime();
        let mut host = Host::with_app_data(runtime.handle().clone(), app_data, || {
            Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
        });
        host.add_shared_folder(folder)
            .expect("seeding the Shared Folder should persist");
    }

    /// A Shared Folder change moves the Receive Folder card live (issue #82):
    /// the control face stays the owner, so adding the first Shared Folder
    /// makes the default `<first Shared Folder>\Received` appear on the open
    /// Settings screen, and removing the only folder drops the card back to
    /// its unset state. The existing tests seed the folder before launch, so
    /// this transition is the one they never exercised.
    #[gpui_kit::test]
    async fn a_shared_folder_change_updates_the_receive_folder_card_live(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let (_base, folder) = temp_subfolder("shared");
        let picked = folder.clone();
        let picker: Box<dyn folder_picker::FolderPicker> = Box::new(move || Some(picked.clone()));
        let (shell_under_test, host) = open_shell_window_with_picker(cx, app_data.path(), picker);
        let TestShell {
            window, runtime, ..
        } = shell_under_test;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
        })
        .unwrap();
        wait_for_settings_loaded(cx, window).await;

        // No Shared Folder yet: the unset state shows and no field renders.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.find("receive-folder-unset").visible(),
                "with no Shared Folder the card starts unset"
            );
            assert!(window.try_find("receive-folder-field").is_none());
            window.click("shared-folders-add", cx);
        })
        .unwrap();

        // Adding the first Shared Folder makes the default Receive Folder
        // appear: the field renders `<Shared Folder>\Received`.
        let canonical = dunce::canonicalize(&folder).expect("the picked folder exists");
        let default_folder = canonical.join("Received");
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window
                .try_find("receive-folder-field")
                .and_then(|field| field.label().map(str::to_string))
                == Some(default_folder.to_string_lossy().into_owned())
        })
        .await;
        assert_eq!(
            runtime_receive_folder(&runtime, &host),
            Some(default_folder),
            "the control face reports the default Receive Folder"
        );

        // Removing the only Shared Folder drops the default again: the card
        // returns to its unset state.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("shared-folder-remove-0", cx);
        })
        .unwrap();
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.try_find("receive-folder-field").is_none()
                && window.try_find("receive-folder-unset").is_some()
        })
        .await;
        assert_eq!(
            runtime_receive_folder(&runtime, &host),
            None,
            "the control face drops the default with the folder"
        );
    }

    /// Reads the Host's Receive Folder off its own runtime, for a non-async
    /// test thread (issue #82).
    fn runtime_receive_folder(
        runtime: &tokio::runtime::Runtime,
        host: &SharedHost,
    ) -> Option<PathBuf> {
        let host = Arc::clone(host);
        runtime.block_on(async move { host.lock().await.receive_folder() })
    }

    /// Reads the Host's concurrency limit off its own runtime, for a
    /// non-async test thread (issue #82).
    fn runtime_concurrency(runtime: &tokio::runtime::Runtime, host: &SharedHost) -> u32 {
        let host = Arc::clone(host);
        runtime.block_on(async move { host.lock().await.concurrency() })
    }

    /// The Receive Folder card's default and Browse… flow through the #80
    /// picker seam (issue #82): with one Shared Folder and no stored choice
    /// the field shows `<first Shared Folder>\Received`; Browse… sets the
    /// picked Receive Folder on the control face and the field follows with
    /// its canonical spelling; a cancelled pick changes nothing.
    #[gpui_kit::test]
    async fn the_receive_folder_defaults_browse_sets_it_and_a_cancelled_pick_changes_nothing(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let (_shared_base, shared) = temp_subfolder("shared");
        let (_picked_base, picked) = temp_subfolder("picked");
        seed_shared_folder(app_data.path(), &shared);

        // The picker's script: the first Browse… picks the Receive Folder, the
        // second cancels.
        let picked_receive_folder = picked.clone();
        let script =
            std::sync::Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
                Some(picked_receive_folder),
                None,
            ])));
        let scripted = std::sync::Arc::clone(&script);
        let picker: Box<dyn folder_picker::FolderPicker> = Box::new(move || {
            scripted
                .lock()
                .expect("the picker script lock")
                .pop_front()
                .expect("the script has an answer for every pick")
        });

        let (shell_under_test, host) = open_shell_window_with_picker(cx, app_data.path(), picker);
        let TestShell {
            window, runtime, ..
        } = shell_under_test;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
        })
        .unwrap();
        wait_for_settings_loaded(cx, window).await;

        // While no choice is stored, the field shows the default: a
        // `Received` subfolder of the first Shared Folder.
        let default_folder = dunce::canonicalize(&shared)
            .expect("the Shared Folder exists")
            .join("Received");
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window
                .try_find("receive-folder-field")
                .and_then(|field| field.label().map(str::to_string))
                == Some(default_folder.to_string_lossy().into_owned())
        })
        .await;

        // Browse… picks the Receive Folder: the control face stores it and
        // the field shows its canonical spelling.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("receive-folder-browse", cx);
        })
        .unwrap();
        let picked_canonical = dunce::canonicalize(&picked).expect("the picked folder exists");
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window
                .try_find("receive-folder-field")
                .and_then(|field| field.label().map(str::to_string))
                == Some(picked_canonical.to_string_lossy().into_owned())
        })
        .await;
        assert_eq!(
            runtime_receive_folder(&runtime, &host),
            Some(picked_canonical.clone()),
            "Browse… sets the Receive Folder on the control face"
        );

        // A cancelled pick changes nothing.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("receive-folder-browse", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("receive-folder-field").label(),
                Some(picked_canonical.to_string_lossy().as_ref()),
                "a cancelled pick leaves the field unchanged"
            );
        })
        .unwrap();
        assert_eq!(
            runtime_receive_folder(&runtime, &host),
            Some(picked_canonical),
            "a cancelled pick leaves the control face unchanged"
        );
    }

    /// Both Settings edits round-trip through the #50 store (issue #82): the
    /// Browse… pick and a typed concurrency limit persist, a relaunch over
    /// the same app-data shows every value again, and deleting the store
    /// restores the defaults on screen (the first Shared Folder's `Received`
    /// subfolder and the limit 3).
    #[gpui_kit::test]
    async fn editing_both_settings_persists_and_deleting_the_store_restores_the_defaults(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let (_shared_base, shared) = temp_subfolder("shared");
        let (_picked_base, picked) = temp_subfolder("picked");
        seed_shared_folder(app_data.path(), &shared);

        // First launch: edit both settings on the same screen.
        let picked_receive_folder = picked.clone();
        let picker: Box<dyn folder_picker::FolderPicker> =
            Box::new(move || Some(picked_receive_folder.clone()));
        let first = open_shell_window_with_picker(cx, app_data.path(), picker).0;
        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
        })
        .unwrap();
        wait_for_settings_loaded(cx, first.window).await;
        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("receive-folder-browse", cx);
        })
        .unwrap();
        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("concurrency-field", cx);
            window.press("backspace", cx);
            window.input("5", cx);
        })
        .unwrap();
        cx.run_until_parked();

        // The store holds both values: a fresh Host over the same app-data
        // loads them, which is what a relaunch of the window does.
        let picked_canonical = dunce::canonicalize(&picked).expect("the picked folder exists");
        {
            let runtime = test_runtime();
            let reloaded = Host::with_app_data(runtime.handle().clone(), app_data.path(), || {
                Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
            });
            assert_eq!(
                reloaded.receive_folder(),
                Some(picked_canonical.clone()),
                "the Receive Folder persisted to the store"
            );
            assert_eq!(
                reloaded.concurrency(),
                5,
                "the concurrency limit persisted to the store"
            );
        }

        // Rebuild the screen from the store: every edited value returns.
        let relaunch: Box<dyn folder_picker::FolderPicker> = Box::new(|| None);
        let second = open_shell_window_with_picker(cx, app_data.path(), relaunch).0;
        cx.update_window(second.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
        })
        .unwrap();
        wait_for_settings_loaded(cx, second.window).await;
        cx.wait_for(second.window, Duration::from_secs(5), |window, _| {
            window
                .try_find("receive-folder-field")
                .and_then(|field| field.label().map(str::to_string))
                == Some(picked_canonical.to_string_lossy().into_owned())
                && window
                    .try_find("concurrency-field")
                    .and_then(|field| field.label().map(str::to_string))
                    == Some("5".to_string())
        })
        .await;

        // Deleting the store restores the defaults on the next launch: with
        // the Shared Folder gone too, the Receive Folder shows the unset
        // state again and the limit back to 3.
        std::fs::remove_file(app_data.path().join("settings.json"))
            .expect("the settings file to dissolve");
        let third = open_shell_window_with_picker(cx, app_data.path(), Box::new(|| None)).0;
        cx.update_window(third.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
        })
        .unwrap();
        wait_for_settings_loaded(cx, third.window).await;
        cx.wait_for(third.window, Duration::from_secs(5), |window, _| {
            window.try_find("receive-folder-field").is_none()
                && window.try_find("receive-folder-unset").is_some()
                && window
                    .try_find("concurrency-field")
                    .and_then(|field| field.label().map(str::to_string))
                    == Some("3".to_string())
        })
        .await;
    }

    /// The concurrency field rejects a draft below 1 the way the port field
    /// rejects an invalid port (issue #82): the error shows, the draft stays
    /// in the field, the last valid limit stays applied and nothing reaches
    /// the control face — which refuses zero anyway.
    #[gpui_kit::test]
    fn an_invalid_concurrency_limit_shows_an_error_and_never_reaches_the_control_face(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, host) = open_shell_window_with_host(cx);
        let TestShell {
            window, runtime, ..
        } = shell_under_test;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
            window.render_frame(cx);
            window.click("concurrency-field", cx);
            window.press("backspace", cx);
            window.input("0", cx);
            window.render_frame(cx);

            assert_eq!(
                window.find("concurrency-field").label(),
                Some("0"),
                "the draft stays in the field"
            );
            assert_eq!(
                window.find("concurrency-error").label(),
                Some(CONCURRENCY_ERROR),
                "a limit below 1 shows the error"
            );
        })
        .unwrap();
        assert_eq!(
            runtime_concurrency(&runtime, &host),
            3,
            "an invalid limit never reaches the control face"
        );

        // Typing a valid limit clears the error and applies it.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.press("backspace", cx);
            window.input("7", cx);
            window.render_frame(cx);
            assert!(
                window.try_find("concurrency-error").is_none(),
                "a valid limit clears the error"
            );
        })
        .unwrap();
        cx.run_until_parked();
        assert_eq!(
            runtime_concurrency(&runtime, &host),
            7,
            "the valid limit reaches the control face"
        );
    }

    /// The scrim is the design's 60% scrim: black at 60% opacity, so the shell
    /// behind it stays visible. The dialog colors come from the tokens module
    /// (`docs/design/tokens.json`), so a token change stays visible to the
    /// color-token test (issue #85).
    #[test]
    fn the_dialog_scrim_is_60_percent_opaque() {
        let (red, green, blue, alpha) = colors::scrim_rgba();
        assert_eq!((red, green, blue), (0., 0., 0.), "the scrim is black");
        assert!(
            (alpha - 0.6).abs() < 1e-6,
            "the scrim is 60% opaque (alpha {alpha})"
        );
    }
}
