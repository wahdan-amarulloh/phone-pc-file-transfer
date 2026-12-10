//! Sidebar atoms from the design's component inventory, drawn with the color
//! tokens in `docs/design/tokens.json`: `StatusPill`, `NavItem`, `InlineBanner`.
//!
//! These are small, dependency-free building blocks for the shell, not a theme
//! system. Each takes an id and an accessible label so headless tests can find
//! and assert on them.

use gpui_kit::assets::IconName;
use gpui_kit::{
    div, px, rgba, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};

use crate::colors;

/// A `StatusPill` / `InlineBanner` tone (docs/design/README.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// `success`, for a running Host.
    Success,
    /// `neutral`, for a stopped Host.
    Neutral,
    /// `warning`, for the plain-HTTP notice.
    Warning,
}

/// The tone's foreground/background pair, straight from the design tokens.
fn tone_colors(tone: Tone) -> (u32, u32) {
    match tone {
        Tone::Success => (colors::SUCCESS, colors::SUCCESS_SUBTLE),
        Tone::Neutral => (colors::TEXT_SECONDARY, colors::RAISED),
        Tone::Warning => (colors::WARNING, colors::WARNING_SUBTLE),
    }
}

/// The server block's `StatusPill`: a small dot and label on the tone's subtle
/// background.
pub fn status_pill(id: &'static str, label: &'static str, tone: Tone) -> impl IntoElement {
    let (fg, bg) = tone_colors(tone);
    div()
        .id(id)
        .test_support()
        .aria_label(label)
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(6.))
        .px(px(10.))
        .py(px(3.))
        .rounded_full()
        .bg(rgba(bg))
        .text_color(rgba(fg))
        .text_size(px(12.))
        .child(div().w(px(6.)).h(px(6.)).rounded_full().bg(rgba(fg)))
        .child(label)
}

/// An inert sidebar `NavItem`. `selected` paints the selected state and is
/// exposed as `aria-selected`; navigation itself is out of scope.
pub fn nav_item(
    id: &'static str,
    label: &'static str,
    icon: IconName,
    selected: bool,
) -> impl IntoElement {
    let (fg, bg) = if selected {
        (colors::TEXT_PRIMARY, colors::SELECTED)
    } else {
        (colors::TEXT_SECONDARY, colors::SIDEBAR)
    };
    div()
        .id(id)
        .test_support()
        .aria_label(label)
        .aria_selected(selected)
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(10.))
        .py(px(8.))
        .rounded_md()
        .bg(rgba(bg))
        .text_color(rgba(fg))
        .text_size(px(14.))
        .child(icon)
        .child(SharedString::from(label))
}

/// A warning `InlineBanner`, used for the plain-HTTP notice pinned to the
/// sidebar bottom.
pub fn inline_banner(id: &'static str, message: &'static str, tone: Tone) -> impl IntoElement {
    let (fg, bg) = tone_colors(tone);
    div()
        .id(id)
        .test_support()
        .aria_label(message)
        .flex()
        .items_start()
        .gap(px(8.))
        .px(px(10.))
        .py(px(10.))
        .rounded_md()
        .bg(rgba(bg))
        .text_color(rgba(fg))
        .text_size(px(12.))
        .child(IconName::TriangleAlert)
        .child(SharedString::from(message))
}
