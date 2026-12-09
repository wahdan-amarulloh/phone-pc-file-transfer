//! Opens a real Windows window with the Explorer pane beside the Drop target
//! pane, so a row can be dragged from one to the other.

use gpui_kit::{
    px, size, AppContext as _, TaskExt as _, TitlebarOptions, WindowBounds, WindowOptions,
};
use host_window_spike::SpikeWorkspace;

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::AllAssets)
        .run(|cx| {
            gpui_kit::init(cx);
            let options = explorer_window_options(cx);
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| SpikeWorkspace::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}

fn explorer_window_options(cx: &gpui_kit::App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::centered(None, size(px(900.), px(600.)), cx)),
        titlebar: Some(TitlebarOptions {
            title: Some("Phone–PC File Transfer — Explorer".into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}
