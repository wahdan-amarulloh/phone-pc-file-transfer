//! The window itself (issue #110): `Shell`, its `Screen` navigation, the
//! `ServerState` and the Start/Stop lifecycle, `Render`, the window options and
//! `run`.
//!
//! What the window shows and how the regions are built is
//! `docs/design/README.md`; this module owns the one window that draws them.
//! Every observed value comes from the snapshot `snapshot.rs` fills, and every
//! Start/Stop task runs on the Host's own runtime (ADR 0005).

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Disableable as _;
use gpui_kit::{
    div, px, rgba, size, AnyElement, App, AppContext as _, Context, Entity,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, TaskExt as _, TestSupportExt as _, Window,
    WindowBounds, WindowOptions,
};
use host_core::{BindSpec, BoundAddr, Host};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;

#[cfg(test)]
use crate::qr;
use crate::widgets::Tone;
use crate::{colors, folder_picker, screens, snapshot, widgets, ObservedState};
#[cfg(test)]
use host_core::{NetworkAdapter, PendingPairingRequest};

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
pub(crate) const SECURITY_SUMMARY_ON: &str = "No password · Approval on";
pub(crate) const SECURITY_SUMMARY_OFF: &str = "No password · Approval off";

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

/// The main-area screen the sidebar nav selects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Screen {
    /// The Explorer placeholder; the default screen.
    #[default]
    Explorer,
    /// The Connection screen (adapter, port and address fields).
    Connection,
    /// The Devices screen (the connected-Device rows with Rename/Revoke and
    /// the waiting rows with Deny/Approve; #49).
    Devices,
    /// The Settings screen (the Shared Folders, Receive Folder, Transfers and
    /// General cards).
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

/// The Host window's shell: a title bar across the top, the sidebar on the
/// left, and the main area beside it.
pub struct Shell {
    pub(crate) host: SharedHost,
    pub(crate) server: ServerState,
    screen: Screen,
    /// The Connection screen's own state (issue #103): the adapter menu, the
    /// port draft and its error, and the QR the card last drew.
    pub(crate) connection: screens::connection::ConnectionScreen,
    /// The Devices screen's own state (#49): the inline rename draft and its
    /// focus. The rows the screen renders come from [`Self::observed`]; the
    /// handlers the screen's buttons drive live in `screens/devices.rs`.
    pub(crate) devices: screens::devices::DevicesScreen,
    /// Set by the events that can change the adapter values (a successful
    /// Start, a Stop, a new selection, the adapter menu opening) and cleared
    /// by the observation loop, which then re-reads them on its next round
    /// instead of waiting out [`ADAPTER_OBSERVATION_ROUNDS`] (issue #102).
    adapter_refresh_requested: Arc<AtomicBool>,
    /// Whether to show the first-Start Windows Firewall explanation, set on the
    /// first successful Start while the persisted flag was unseen (issue #40).
    firewall_tip_visible: bool,
    /// Whether the boot decision (issue #83) has been taken: start the Host at
    /// launch iff the persisted start-on-launch choice is on. The observation
    /// loop applies every new snapshot, so a one-shot latch keeps the decision
    /// from re-running — above all from restarting the Host after the user
    /// presses Stop, which changes the snapshot.
    boot_decision_made: bool,
    /// The control-face state the whole window renders from, filled by the
    /// observation poll (issues #84, #102): the Approval state, the pending
    /// Pairing requests, the Shared Folders, the Receive Folder, the Transfer
    /// limit, the password state, the Pairing Token and the Connection card's
    /// adapter, port and URL values.
    pub(crate) observed: ObservedState,
    /// The password card's own state (issue #104): its inline flow, the set
    /// form's two drafts and its validation error, and the two fields' focus
    /// handles.
    pub(crate) password: screens::password::PasswordCard,
    /// The Settings screen's own state (issue #105): the concurrency draft
    /// (the text the user is typing), its validation error and the field's
    /// focus handle. The Shared Folders and Receive Folder cards the screen
    /// renders come from [`Self::observed`]; the handlers the screen's buttons
    /// drive live in its module.
    pub(crate) settings: screens::settings::SettingsScreen,
    /// The folder picker behind the Settings screen's "Add folder…" and
    /// "Browse…" actions (issue #80). The shell owns it so a headless test
    /// injects a picker instead of the native dialog. Taken out while a pick
    /// runs on the background task (issue #123): a native dialog's modal
    /// message pump must never run inside a click handler, where the `App`
    /// is mutably borrowed.
    pub(crate) folder_picker: folder_picker::HeldFolderPicker,
}

impl Shell {
    /// Builds the shell around the given stopped Host. The constructor seeds
    /// nothing: `ObservedState` starts empty and the observation loop
    /// started by [`Shell::with_folder_picker`] fills it from the control
    /// face — the adapter list, the persisted preferred port and selected
    /// adapter included — so the poll is the window's only refresh path
    /// (issues #45, #84, #102).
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
        // The observation loop owns the reading (issues #84, #102); the shell
        // keeps a clone of the refresh flag so its events can request an
        // adapter refresh. See `snapshot::Observation::spawn` for the
        // single-poll rule, the adapter cadence and the refresh flag.
        let adapter_refresh_requested = Arc::new(AtomicBool::new(false));
        snapshot::Observation::new(Arc::clone(&host), Arc::clone(&adapter_refresh_requested))
            .spawn(cx, |this, cx, observed| {
                this.connection.seed_port(observed.preferred_port);
                this.settings.seed_limit(observed.concurrency);
                this.observed = observed;
                // The boot decision (issue #83) is taken on the first
                // snapshot — round 0, which already carries the adapter
                // enumeration `start_server` persists — and never again: a
                // later snapshot must not restart the Host, notably after the
                // user presses Stop.
                if !this.boot_decision_made {
                    this.boot_decision_made = true;
                    if this.observed.start_on_launch && matches!(this.server, ServerState::Stopped)
                    {
                        this.start_server(cx);
                    }
                }
                cx.notify();
            });
        Self {
            host,
            server: ServerState::Stopped,
            screen: Screen::Explorer,
            connection: screens::connection::ConnectionScreen::new(cx),
            devices: screens::devices::DevicesScreen::new(cx),
            adapter_refresh_requested,
            firewall_tip_visible: false,
            boot_decision_made: false,
            observed: ObservedState::default(),
            password: screens::password::PasswordCard::new(cx),
            settings: screens::settings::SettingsScreen::new(cx),
            folder_picker: Some(folder_picker),
        }
    }

    /// The server block's current state, for the tests (a small test seam, like
    /// [`Shell::rendered_qr`]).
    #[cfg(test)]
    pub fn server_state(&self) -> &ServerState {
        &self.server
    }

    /// The QR code the Connection screen last rendered (a small test seam): its
    /// payload and module matrix, or `None` while the Host is stopped.
    #[cfg(test)]
    pub fn rendered_qr(&self) -> Option<&qr::QrEncoding> {
        self.connection.rendered_qr()
    }

    /// The pending Pairing requests the observation poll last read from the
    /// control face (issue #84): empty while the Host is stopped.
    #[cfg(test)]
    pub fn pending_pairing_requests(&self) -> &[PendingPairingRequest] {
        &self.observed.pending_pairing_requests
    }

    /// The active Transfers the observation poll last read from the control
    /// face (issue #131): `running` and `paused` rows only, empty while the
    /// Host is stopped.
    #[cfg(test)]
    pub fn active_transfers(&self) -> &[crate::ObservedTransfer] {
        &self.observed.active_transfers
    }

    /// The adapter the Connection screen currently selects, once the Host's
    /// adapter list has loaded: the snapshot's selection, refreshed by the
    /// observation poll (issue #102).
    #[cfg(test)]
    pub fn selected_adapter(&self) -> Option<&NetworkAdapter> {
        self.observed.selected_adapter.as_ref()
    }

    /// The preferred port applied on the next Start: the snapshot's value,
    /// refreshed by the observation poll (issue #102).
    #[cfg(test)]
    pub fn preferred_port(&self) -> u16 {
        self.observed.preferred_port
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
    /// The bind uses the port draft when it is a valid port, and the snapshot's
    /// preferred port otherwise, so a changed port applies on the next Start
    /// and a running Host is never rebound live. The selected adapter's URL is
    /// not composed here: the observation loop reads it from the control face
    /// once the Host reports running (issue #102).
    fn start_server(&mut self, cx: &mut Context<Self>) {
        self.server = ServerState::Starting;
        cx.notify();

        let host = Arc::clone(&self.host);
        let selected = self.observed.selected_adapter.clone();
        let preferred_port = self.connection.pending_port(self.observed.preferred_port);
        cx.spawn(async move |this, cx| {
            let (started, show_firewall_tip) = {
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
                let show_firewall_tip = unseen && started.is_ok();
                if show_firewall_tip {
                    // Best-effort: a failed write must not undo the Start.
                    let _ = host.set_firewall_explanation_seen(true);
                }
                // While running with a password set, the QR carries a Pairing
                // Token (issue #61). A Start after a fresh launch has none
                // (Stop clears it, #58), so mint one only if the run has none;
                // a token set while stopped is kept rather than needlessly
                // invalidated. The observation loop picks it up on its next
                // round (issue #102).
                if started.is_ok() && host.password_required() && host.pairing_token().is_none() {
                    let _ = host.regenerate_pairing_token();
                }
                (started, show_firewall_tip)
            };
            let _ = this.update(cx, |this, cx| {
                this.finish_start(started, show_firewall_tip, cx);
            });
        })
        .detach();
    }

    /// Asks the observation loop to re-read the adapter values (`adapters`,
    /// `selected_adapter`, `connection_url`) on its next round instead of
    /// waiting out [`ADAPTER_OBSERVATION_ROUNDS`] (issue #102): the events
    /// that can change them call this, so the Connection card never shows a
    /// stale list, port or URL after the user acts. The loop clears the flag
    /// when it honours it.
    pub(crate) fn request_adapter_refresh(&self) {
        self.adapter_refresh_requested
            .store(true, Ordering::Relaxed);
    }

    /// Records the outcome of `Host::start`: the bound address becomes the
    /// sidebar's display URL, or the block returns to Stopped. `show_firewall_tip`
    /// raises the first-Start explanation exactly once (issue #40). The
    /// Connection card's URL and the Pairing Token the QR carries follow on the
    /// next observation round (issue #102).
    fn finish_start(
        &mut self,
        started: std::io::Result<BoundAddr>,
        show_firewall_tip: bool,
        cx: &mut Context<Self>,
    ) {
        self.firewall_tip_visible = show_firewall_tip;
        self.server = match started {
            Ok(bound) => ServerState::Running(display_url(&bound)),
            Err(_) => ServerState::Stopped,
        };
        if self.server.is_running() {
            // Start changed what the Connection card shows: the bound port is
            // new and a fresh run's adapter state may differ, so the next
            // round re-reads the adapter values at once (issue #102).
            self.request_adapter_refresh();
        }
        cx.notify();
    }

    /// Stops the Host and returns the server block to Stopped.
    ///
    /// Stop clears the run's Pairing Token and pending Pairing requests
    /// host-side (issues #58, #84); the observation loop drops them and the
    /// Connection card's URL from the snapshot on its next round, exactly as it
    /// picks up any other control-face change (issue #102).
    fn stop_server(&mut self, cx: &mut Context<Self>) {
        self.server = ServerState::Stopping;
        self.firewall_tip_visible = false;
        cx.notify();

        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            host.lock().await.stop().await;
            let _ = this.update(cx, |this, cx| {
                this.server = ServerState::Stopped;
                // Stop drops the composed URL from the control face, so the
                // next round re-reads the adapter values at once and the QR
                // never lingers over a dead address (issue #102).
                this.request_adapter_refresh();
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
                            .aria_label(if self.observed.approval_required {
                                "Approval on"
                            } else {
                                "Approval off"
                            })
                            .test_support()
                            .on_click(cx.listener(|this, _, _window, cx| this.toggle_approval(cx))),
                    ),
            )
    }

    /// The sidebar's nav list: Explorer, Connection, Devices and Settings all
    /// switch the main area (#49 wires Devices; #103 and #105 the others). The
    /// Devices item carries the connected-Device count badge, cleared at zero.
    fn render_nav(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let explorer_selected = self.screen == Screen::Explorer;
        let connection_selected = self.screen == Screen::Connection;
        let devices_selected = self.screen == Screen::Devices;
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
                widgets::nav_item_with_badge(
                    "nav-devices",
                    "Devices",
                    IconName::Phone,
                    devices_selected,
                    Some(self.connected_device_count()),
                    "nav-devices-badge",
                )
                .test_support()
                .on_click(
                    cx.listener(|this, _, _window, cx| this.show_screen(Screen::Devices, cx)),
                ),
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
                            Screen::Devices => self.render_devices(cx).into_any_element(),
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
    use crate::test_support::*;
    use gpui_kit::test::{TestAppContextExt as _, TestWindowExt as _};
    use gpui_kit::TestAppContext;
    use std::time::Duration;
    use tempfile::TempDir;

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
                "Connection is unselected"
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
            // Devices is built (issue #49): clicking it switches the main area
            // like Connection does.
            window.render_frame(cx);
            window.click("nav-devices", cx);
            window.render_frame(cx);

            assert_eq!(
                window.find("nav-devices").selected(),
                Some(true),
                "clicking Devices selects the nav item"
            );
            assert!(
                window.find("devices-screen").visible(),
                "the main area switches to the Devices screen"
            );
        })
        .unwrap();
    }

    /// Clicking the Devices nav item switches the main area to the Devices
    /// screen and selects the item (issue #49). With no Devices the screen
    /// shows its empty state; the nav badge is covered separately.
    #[gpui_kit::test]
    fn clicking_devices_switches_the_main_area_to_the_devices_screen(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let TestShell { window, .. } = open_shell_window(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-devices", cx);
            window.render_frame(cx);

            assert_eq!(
                window.find("nav-devices").selected(),
                Some(true),
                "clicking Devices selects the nav item"
            );
            assert_eq!(
                window.find("nav-explorer").selected(),
                Some(false),
                "Explorer is no longer selected"
            );
            assert!(
                window.find("devices-screen").visible(),
                "the main area switches to the Devices screen"
            );
            assert!(window.try_find("explorer-placeholder").is_none());
            assert_eq!(
                window.find("devices-empty-state").label(),
                Some("No devices yet"),
                "a Host with no Devices shows the empty state"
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

    /// After Stop, the observed pending list is empty on the observation round
    /// that follows the Stop, and on the poll rounds that keep running against
    /// the stopped Host (issues #84, #102).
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

        // Stop: the run's Pairing requests clear with the Host's run, and the
        // window follows on the next observation round (issue #102).
        click_server_toggle(cx, window);
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Stopped));
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            shell.read(cx).pending_pairing_requests().is_empty()
        })
        .await;

        // And they stay empty while the poll keeps running against the stopped
        // Host.
        past_poll_rounds(cx, 2).await;
        assert!(
            cx.read(|cx| shell.read(cx).pending_pairing_requests().is_empty()),
            "the poll must not bring a cleared request back"
        );
    }

    /// The Settings General card's start-on-launch Toggle (issue #83): a fresh
    /// store starts off, turning it on writes the choice through the control
    /// face, and a fresh Host over the same app-data — what a relaunch reads —
    /// reports it on. The Toggle's on/off state is assertable headlessly.
    #[gpui_kit::test]
    async fn turning_start_on_launch_on_persists_across_relaunch(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let (shell_under_test, host) =
            open_shell_window_with_picker(cx, app_data.path(), Box::new(|| None));
        let TestShell {
            window, runtime, ..
        } = shell_under_test;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
        })
        .unwrap();
        // A fresh store: the observation round fills the snapshot off.
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window
                .try_find("start-on-launch-toggle")
                .and_then(|toggle| toggle.checked())
                == Some(false)
        })
        .await;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("start-on-launch-toggle", cx);
        })
        .unwrap();
        // The Toggle follows the control face on the next observation round.
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window
                .try_find("start-on-launch-toggle")
                .and_then(|toggle| toggle.checked())
                == Some(true)
        })
        .await;
        assert!(
            runtime_start_on_launch(&runtime, &host),
            "the click wrote the on choice through the control face"
        );

        let reloaded_runtime = test_runtime();
        let reloaded =
            Host::with_app_data(reloaded_runtime.handle().clone(), app_data.path(), || {
                Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
            });
        assert!(
            reloaded.start_on_launch(),
            "the on choice persisted to the store"
        );
    }

    /// Turning the start-on-launch Toggle off persists too (issue #83): a
    /// store seeded on shows the Toggle on, one click turns it off, and a
    /// fresh Host over the same app-data reports it off.
    #[gpui_kit::test]
    async fn turning_start_on_launch_off_persists_across_relaunch(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        seed_start_on_launch(app_data.path(), true);
        let TestShell {
            window,
            runtime: _runtime,
            ..
        } = open_shell_window_with_app_data(cx, app_data.path());

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
        })
        .unwrap();
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window
                .try_find("start-on-launch-toggle")
                .and_then(|toggle| toggle.checked())
                == Some(true)
        })
        .await;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("start-on-launch-toggle", cx);
        })
        .unwrap();
        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window
                .try_find("start-on-launch-toggle")
                .and_then(|toggle| toggle.checked())
                == Some(false)
        })
        .await;

        let runtime = test_runtime();
        let reloaded = Host::with_app_data(runtime.handle().clone(), app_data.path(), || {
            Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
        });
        assert!(
            !reloaded.start_on_launch(),
            "the off choice persisted to the store"
        );
    }

    /// Booting with the persisted start-on-launch choice on starts the Host
    /// through the existing Start path (issue #83): the server block reaches
    /// Running with its bound URL, with no user action.
    #[gpui_kit::test]
    fn booting_with_start_on_launch_starts_the_host(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        seed_start_on_launch(app_data.path(), true);
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_app_data(cx, app_data.path());

        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("server-status-pill").label(),
                Some("Running"),
                "the boot Start moves the server block to Running"
            );
            assert!(
                window
                    .find("host-url")
                    .label()
                    .is_some_and(|url| url.starts_with("http://")),
                "the Running server block shows its bound URL"
            );
        })
        .unwrap();
    }

    /// Booting with the persisted start-on-launch choice off stays stopped,
    /// exactly as before (issue #83).
    #[gpui_kit::test]
    async fn booting_with_start_on_launch_off_stays_stopped(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let TestShell { window, shell, .. } = open_shell_window_with_app_data(cx, app_data.path());

        past_poll_rounds(cx, 2).await;
        assert!(
            matches!(
                cx.read(|cx| shell.read(cx).server_state().clone()),
                ServerState::Stopped
            ),
            "an off choice leaves the Host stopped at boot"
        );
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("server-status-pill").label(),
                Some("Stopped"),
                "the stopped boot shows the Stopped pill"
            );
        })
        .unwrap();
    }

    /// The boot start is a one-shot latch (issue #83): stopping a Host that
    /// started at boot must not restart it. The Approval flip after the Stop
    /// forces a later observation apply — a snapshot change taken while the
    /// Host is Stopped — so an unlatchable "start when the choice is on" would
    /// bring the server back.
    #[gpui_kit::test]
    async fn stopping_a_boot_started_host_does_not_restart_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        seed_start_on_launch(app_data.path(), true);
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_app_data(cx, app_data.path());

        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        click_server_toggle(cx, window);
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Stopped));

        // Perturb the control face so a later observation apply fires while
        // the Host is Stopped: the snapshot changes and the loop applies it.
        click_approval_toggle(cx, window);
        past_poll_rounds(cx, 2).await;
        assert!(
            matches!(
                cx.read(|cx| shell.read(cx).server_state().clone()),
                ServerState::Stopped
            ),
            "the boot start must not re-run after a Stop"
        );
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("security-summary").label(),
                Some(SECURITY_SUMMARY_OFF),
                "the Approval flip's snapshot apply landed after the Stop"
            );
            assert_eq!(
                window.find("server-status-pill").label(),
                Some("Stopped"),
                "the server block stays Stopped after the user's Stop"
            );
        })
        .unwrap();
    }

    // ---- the active Transfers in the observed snapshot (issue #131) ----

    /// Issue #131, criterion 1: a `running` download started through the
    /// network face appears in the Shell's observed snapshot with the fields
    /// the Stop-confirm dialog renders — name, direction, bytes, size, state,
    /// Device display name and the Folder Transfer id — in the control face's
    /// order. The rows come from the observation poll, so the test reads
    /// `Shell::observed` only; the transfer registry is never touched.
    #[gpui_kit::test]
    async fn a_running_download_is_observed_with_its_fields(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let fixture = open_shell_with_in_flight_download(
            cx,
            "VID_20261128_174201.mp4",
            &vec![b'x'; 8 * 1024 * 1024],
        );
        let InFlightDownloadFixture {
            shell: test_shell,
            host,
            download,
            ..
        } = fixture;
        let TestShell {
            window,
            shell,
            runtime,
            ..
        } = test_shell;

        // The observation poll carries the running row into the snapshot.
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            !shell.read(cx).active_transfers().is_empty()
        })
        .await;

        // The row's fields match the control face's record, read through the
        // same seam for the comparison values only.
        let control = {
            let host = Arc::clone(&host);
            runtime.block_on(async move {
                host.lock()
                    .await
                    .transfers()
                    .into_iter()
                    .next()
                    .expect("the control face holds the running row")
            })
        };
        let device_name = {
            let host = Arc::clone(&host);
            runtime
                .block_on(async move { host.lock().await.connected_devices() })
                .into_iter()
                .next()
                .expect("the downloading Device is connected")
                .display_name
        };
        let observed = cx.read(|cx| shell.read(cx).active_transfers()[0].clone());
        assert_eq!(observed.transfer_id, control.transfer_id);
        assert_eq!(
            observed.name, control.name,
            "the row's name is the file's name under its Shared Folder"
        );
        assert_eq!(
            observed.direction, control.direction,
            "the dialog renders the direction word"
        );
        assert!(
            observed.bytes > 0 && observed.bytes <= control.size,
            "the row carries the bytes read so far: {}",
            observed.bytes
        );
        assert_eq!(observed.size, control.size);
        assert_eq!(
            download.size, control.size,
            "the in-flight download reports the same size as the row"
        );
        assert_eq!(observed.state, "running");
        assert_eq!(
            observed.folder_transfer_id, control.folder_transfer_id,
            "a single-file download carries no Folder Transfer id"
        );
        assert_eq!(
            observed.device_name, device_name,
            "the Device's display name is resolved from the connected Devices"
        );
    }

    /// Issue #131, criterion 2: a row's byte count advancing shows up in a
    /// later observation round — the 200 ms poll is the update path, no new
    /// feed subscription. The test moves the bytes through the same in-flight
    /// download and waits for the snapshot to follow.
    #[gpui_kit::test]
    async fn an_observed_row_advances_after_bytes_move(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let mut fixture =
            open_shell_with_in_flight_download(cx, "advance.bin", &vec![b'y'; 8 * 1024 * 1024]);
        let TestShell { window, shell, .. } = fixture.shell;
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            !shell.read(cx).active_transfers().is_empty()
        })
        .await;
        let before = cx.read(|cx| shell.read(cx).active_transfers()[0].bytes);

        // More bytes move on the in-flight download; the next poll round must
        // carry the new count.
        fixture.download.read_more(1024 * 1024);
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            shell.read(cx).active_transfers()[0].bytes > before
        })
        .await;
    }

    /// Issue #131, criterion 3: `done`, `failed` and `cancelled` are not
    /// active — a finished download leaves the snapshot's list empty on the
    /// next round, and with the Host stopped the list stays empty.
    #[gpui_kit::test]
    async fn only_running_and_paused_rows_are_observed_active(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let mut fixture =
            open_shell_with_in_flight_download(cx, "quick.bin", &vec![b'z'; 8 * 1024 * 1024]);
        let TestShell {
            window,
            shell,
            runtime,
            ..
        } = fixture.shell;

        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            !shell.read(cx).active_transfers().is_empty()
        })
        .await;

        // Let the download finish: the row turns `done`, and the next
        // observation round drops it from the active list.
        loop {
            let read = fixture.download.read_more(64 * 1024);
            if read == 0 {
                break;
            }
        }
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            shell.read(cx).active_transfers().is_empty()
        })
        .await;

        // Stop: the Run State's Transfers clear, and the list stays empty.
        click_server_toggle(cx, window);
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Stopped));
        past_poll_rounds(cx, 2).await;
        assert!(
            cx.read(|cx| shell.read(cx).active_transfers().is_empty()),
            "a stopped Host observes no active Transfers"
        );
        // The control face agrees, read through the same seam.
        let host = Arc::clone(&fixture.host);
        assert!(
            runtime.block_on(async move { host.lock().await.transfers().is_empty() }),
            "the Stop cleared the Run State's Transfers"
        );
    }
}
