//! The Host window: the GPUI shell around the UI-free Host core.
//!
//! `host-core` stays free of any window toolkit (ADR 0003). This crate owns the
//! window, the GPUI executor and the Host's own tokio runtime; the Host starts
//! stopped, and closing the window stops it and quits the process (ADR 0005).
//!
//! The shell follows `docs/design/README.md` and the colors in
//! `docs/design/tokens.json`: a 40 px title bar across the top, a 264 px left
//! sidebar, and the main area beside it. The sidebar carries the server block
//! (status pill, URL, Start/Stop button, security summary), the inert nav list
//! and the plain-HTTP notice pinned at the bottom.

pub mod colors;
pub mod widgets;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::Disableable as _;
use gpui_kit::{
    div, px, rgba, size, App, AppContext as _, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, StatefulInteractiveElement as _,
    Styled as _, TaskExt as _, TestSupportExt as _, Window, WindowBounds, WindowOptions,
};
use host_core::{BindSpec, BoundAddr, Host};
use std::sync::Arc;
use tokio::sync::Mutex;
use widgets::Tone;

/// The Host and its runtime, shared between boot and the quit handler.
///
/// The Host runs every task on the dedicated multi-thread runtime's handle; the
/// GPUI executor stays separate (ADR 0005).
pub type SharedHost = Arc<Mutex<Host>>;

/// The mono font for URL fields (docs/design/tokens.json, "fonts.mono").
pub const MONO_FONT: &str = "JetBrains Mono";

/// The concise security summary under the Start/Stop button
/// (docs/design/README.md, "Approval dialog").
const SECURITY_SUMMARY: &str = "No password · Approval on";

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
/// cannot open. Until the adapter picker (#42) composes the URL from a real
/// adapter address, the window shows loopback at the bound port.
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
    host: SharedHost,
    server: ServerState,
}

impl Shell {
    /// Builds the shell around the given stopped Host.
    pub fn new(_window: &mut Window, _cx: &mut Context<Self>, host: SharedHost) -> Self {
        Self {
            host,
            server: ServerState::Stopped,
        }
    }

    /// The server block's current state, for tests and later tickets.
    pub fn server_state(&self) -> &ServerState {
        &self.server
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
    fn start_server(&mut self, cx: &mut Context<Self>) {
        self.server = ServerState::Starting;
        cx.notify();

        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            let started = host.lock().await.start(BindSpec::AllInterfaces).await;
            let _ = this.update(cx, |this, cx| this.finish_start(started, cx));
        })
        .detach();
    }

    /// Records the outcome of `Host::start`: the bound address becomes the
    /// sidebar's display URL, or the block returns to Stopped.
    fn finish_start(&mut self, started: std::io::Result<BoundAddr>, cx: &mut Context<Self>) {
        self.server = match started {
            Ok(bound) => ServerState::Running(display_url(&bound)),
            Err(_) => ServerState::Stopped,
        };
        cx.notify();
    }

    /// Stops the Host and returns the server block to Stopped.
    fn stop_server(&mut self, cx: &mut Context<Self>) {
        self.server = ServerState::Stopping;
        cx.notify();

        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            host.lock().await.stop().await;
            let _ = this.update(cx, |this, cx| {
                this.server = ServerState::Stopped;
                cx.notify();
            });
        })
        .detach();
    }

    /// The sidebar's server block: status pill, URL field, Start/Stop button
    /// and the security summary (docs/design/README.md).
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
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_MUTED))
                    .child(SECURITY_SUMMARY),
            )
    }

    /// The sidebar's inert nav list: Explorer (selected), Connection, Devices
    /// and Settings.
    fn render_nav(&self) -> impl IntoElement {
        const ITEMS: [(&str, &str, IconName, bool); 4] = [
            ("nav-explorer", "Explorer", IconName::Folder, true),
            ("nav-connection", "Connection", IconName::Globe, false),
            ("nav-devices", "Devices", IconName::Phone, false),
            (
                "nav-settings",
                "Settings",
                IconName::SlidersHorizontal,
                false,
            ),
        ];

        div()
            .id("sidebar-nav")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(12.))
            .children(
                ITEMS.into_iter().map(|(id, label, icon, selected)| {
                    widgets::nav_item(id, label, icon, selected)
                }),
            )
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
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
                            .child(self.render_nav())
                            .child(div().flex_1())
                            .child(div().id("sidebar-footer").px(px(12.)).pb(px(12.)).child(
                                widgets::inline_banner(
                                    "plain-http-notice",
                                    PLAIN_HTTP_NOTICE,
                                    Tone::Warning,
                                ),
                            )),
                    )
                    .child(
                        div()
                            .id("main-area")
                            .test_support()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .bg(rgba(colors::WINDOW))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .text_color(rgba(colors::TEXT_MUTED))
                                    .child("Main area"),
                            ),
                    ),
            )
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
    use gpui_kit::base::Root;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::TestAppContext;
    use std::time::{Duration, Instant};

    /// The shell under test, plus the Host runtime it runs on. The runtime is
    /// kept alive for the whole test so the Host's tasks can complete.
    struct TestShell {
        window: gpui_kit::AnyWindowHandle,
        shell: Entity<Shell>,
        _runtime: Arc<tokio::runtime::Runtime>,
    }

    /// Opens the shell in a headless 1440 × 900 window, backed by a real Host
    /// runtime so Start and Stop do real work.
    fn open_shell_window(cx: &mut TestAppContext) -> TestShell {
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(1)
                .build()
                .expect("the test Host runtime should build"),
        );
        let host: SharedHost = Arc::new(Mutex::new(Host::new(runtime.handle().clone())));

        let mut built = None;
        let build = |window: &mut Window, cx: &mut Context<Root>| {
            let shell = cx.new(|cx| Shell::new(window, cx, Arc::clone(&host)));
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
            _runtime: runtime,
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
        // Keep the Host runtime alive for the whole test (the `_runtime` binding
        // must outlive the destructuring result, so it cannot be `..`).
        let TestShell {
            window,
            shell,
            _runtime,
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
        let TestShell {
            window,
            shell,
            _runtime,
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
}
