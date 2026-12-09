//! The Host window: the GPUI shell around the UI-free Host core.
//!
//! `host-core` stays free of any window toolkit (ADR 0003). This crate owns the
//! window, the GPUI executor and the Host's own tokio runtime; the Host starts
//! stopped, and closing the window stops it and quits the process (ADR 0005).
//!
//! The shell follows `docs/design/README.md` and the colors in
//! `docs/design/tokens.json`: a 40 px title bar across the top, a 264 px left
//! sidebar, and the main area beside it. Sidebar contents arrive in later
//! tickets.

pub mod colors;

use gpui_kit::{
    div, px, rgba, size, App, AppContext as _, Context, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, Styled as _, TaskExt as _, TestSupportExt as _,
    Window, WindowBounds, WindowOptions,
};
use host_core::Host;
use std::sync::Arc;
use tokio::sync::Mutex;

/// The Host and its runtime, shared between boot and the quit handler.
///
/// The Host runs every task on the dedicated multi-thread runtime's handle; the
/// GPUI executor stays separate (ADR 0005).
pub type SharedHost = Arc<Mutex<Host>>;

/// The window width, in pixels (docs/design/README.md).
pub const WINDOW_WIDTH: f32 = 1440.;

/// The window height, in pixels (docs/design/README.md).
pub const WINDOW_HEIGHT: f32 = 900.;

/// The title bar height, in pixels (docs/design/README.md, "Shell").
pub const TITLE_BAR_HEIGHT: f32 = 40.;

/// The left sidebar width, in pixels (docs/design/README.md, "Shell").
pub const SIDEBAR_WIDTH: f32 = 264.;

/// The Host window's shell: a title bar across the top, the sidebar on the
/// left, and the main area beside it.
pub struct Shell;

impl Shell {
    /// Builds the shell. It holds no state yet; it takes the window and context
    /// so later tickets can construct the sidebar and main-area state here.
    pub fn new(_window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self
    }
}

impl Render for Shell {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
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
                            .bg(rgba(colors::SIDEBAR))
                            .border_r_1()
                            .border_color(rgba(colors::BORDER)),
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

/// Opens the Host window's shell.
pub fn open_shell(
    cx: &mut App,
) -> gpui_kit::Task<gpui_kit::Result<(gpui_kit::AnyWindowHandle, Entity<Shell>)>> {
    gpui_kit::open_window(shell_window_options(cx), cx, |window, cx| {
        cx.new(|cx| Shell::new(window, cx))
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
            open_shell(cx).detach_and_log_err(cx);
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

    /// Opens the shell in a headless 1440 × 900 window.
    fn open_shell_window(cx: &mut TestAppContext) -> gpui_kit::AnyWindowHandle {
        let build = |window: &mut Window, cx: &mut Context<Root>| {
            let shell = cx.new(|cx| Shell::new(window, cx));
            Root::new(shell, window, cx)
        };
        cx.open_window(size(px(WINDOW_WIDTH), px(WINDOW_HEIGHT)), build)
            .into()
    }

    #[gpui_kit::test]
    fn the_title_bar_spans_the_window_top(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let window = open_shell_window(cx);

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
        let window = open_shell_window(cx);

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
        let window = open_shell_window(cx);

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

    /// The quit handler's cleanup step: a running Host is stopped on its own
    /// runtime and releases its port, so nothing lingers behind the window.
    #[tokio::test(flavor = "multi_thread")]
    async fn stopping_a_running_host_on_quit_releases_its_port() {
        let mut host = Host::new(tokio::runtime::Handle::current());
        let url = host.start().await.expect("the Host should start");
        let addr = url.trim_start_matches("http://").to_string();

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
