//! Sidebar and Connection atoms from the design's component inventory, drawn
//! with the color tokens in `docs/design/tokens.json`: `StatusPill`, `NavItem`,
//! `InlineBanner`, `TextField`, `Dropdown` and `Toggle`.
//!
//! These are small, dependency-free building blocks for the shell, not a theme
//! system. Each exposes its state so headless tests can find and assert on it;
//! most take their accessible label themselves, while the Toggle is
//! presentational — its owner supplies the label with `.aria_label(...)`.
//! Interaction (click handlers, focus, key handling) is wired by the owner too.

use gpui_kit::assets::IconName;
use gpui_kit::{
    div, px, rgba, Div, ElementId, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    Toggled,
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
/// background. The id and label are generic because the Devices rows (#49)
/// draw one pill per row with a per-row id.
pub fn status_pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: Tone,
) -> impl IntoElement {
    let (fg, bg) = tone_colors(tone);
    let label = label.into();
    div()
        .id(id)
        .test_support()
        .aria_label(label.clone())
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

/// A sidebar `NavItem`. `selected` paints the selected state and is exposed as
/// `aria-selected`. The owner adds `.test_support()` and a click handler for the
/// active items; this atom stays presentational so inert items can reuse it.
pub fn nav_item(
    id: &'static str,
    label: &'static str,
    icon: IconName,
    selected: bool,
) -> Stateful<Div> {
    let (fg, bg) = if selected {
        (colors::TEXT_PRIMARY, colors::SELECTED)
    } else {
        (colors::TEXT_SECONDARY, colors::SIDEBAR)
    };
    div()
        .id(id)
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

/// A `Badge` atom (docs/design/README.md, Atoms: "Badge | Count"): the count in
/// a raised pill on the right of a row. The Devices nav item carries the
/// connected-Device count (#49).
pub fn badge(id: &'static str, count: u32) -> impl IntoElement {
    let label = SharedString::from(count.to_string());
    div()
        .id(id)
        .test_support()
        .aria_label(label.clone())
        .flex_shrink_0()
        .px(px(6.))
        .py(px(1.))
        .rounded_full()
        .bg(rgba(colors::RAISED))
        .text_color(rgba(colors::TEXT_SECONDARY))
        .text_size(px(11.))
        .child(label)
}

/// A `NavItem` with the optional count `Badge` on its right (docs/design/README.md,
/// component inventory: "NavItem | state: default, selected; Label; Show badge").
/// The badge is drawn only when `badge` is non-zero, so a cleared count shows no
/// badge at all (#49). The owner adds `.test_support()` and the click handler,
/// exactly like [`nav_item`].
pub fn nav_item_with_badge(
    id: &'static str,
    label: &'static str,
    icon: IconName,
    selected: bool,
    badge: Option<u32>,
    badge_id: &'static str,
) -> Stateful<Div> {
    let item = nav_item(id, label, icon, selected);
    match badge {
        Some(count) if count > 0 => item
            .child(div().flex_1())
            .child(self::badge(badge_id, count)),
        _ => item,
    }
}

/// A `TextField` (docs/design/README.md, Atoms). `mono` uses the mono font for
/// URLs and ports (docs/design/tokens.json, "fonts.mono"). The value is also
/// the accessible label so tests can read it. The owner adds `.test_support()`
/// and, for editable fields, focus and key handling.
pub fn text_field(id: &'static str, value: SharedString, mono: bool) -> Stateful<Div> {
    let field = div()
        .id(id)
        .aria_label(value.clone())
        .flex()
        .items_center()
        .px(px(10.))
        .py(px(7.))
        .w_full()
        .rounded_md()
        .bg(rgba(colors::RAISED))
        .border_1()
        .border_color(rgba(colors::BORDER))
        .text_size(px(13.))
        .text_color(rgba(colors::TEXT_PRIMARY))
        .child(value);
    if mono {
        field.font_family(crate::MONO_FONT)
    } else {
        field
    }
}

/// A `Dropdown`'s closed control (docs/design/README.md, Atoms): the current
/// value plus a chevron. `open` is exposed as `aria-expanded`. The owner adds
/// `.test_support()` and the open/close click handler.
pub fn dropdown(id: &'static str, value: SharedString, open: bool) -> Stateful<Div> {
    div()
        .id(id)
        .aria_label(value.clone())
        .aria_expanded(open)
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .px(px(10.))
        .py(px(7.))
        .rounded_md()
        .bg(rgba(colors::RAISED))
        .border_1()
        .border_color(rgba(colors::BORDER))
        .text_size(px(13.))
        .text_color(rgba(colors::TEXT_PRIMARY))
        .child(value)
        .child(IconName::ChevronDown)
}

/// A `Dropdown` option. `selected` paints the selected state and a check mark.
/// The owner adds `.test_support()` and a click handler.
pub fn dropdown_option(id: SharedString, label: SharedString, selected: bool) -> Stateful<Div> {
    let (fg, bg) = if selected {
        (colors::TEXT_PRIMARY, colors::SELECTED)
    } else {
        (colors::TEXT_PRIMARY, colors::RAISED)
    };
    let option = div()
        .id(id)
        .aria_label(label.clone())
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .px(px(10.))
        .py(px(7.))
        .rounded_md()
        .bg(rgba(bg))
        .text_color(rgba(fg))
        .text_size(px(13.))
        .child(label);
    if selected {
        option.child(IconName::Check)
    } else {
        option
    }
}

/// A `Toggle` (docs/design/README.md, component inventory: "state: on, off"):
/// a pill-shaped track with a knob, accent-filled when on and raised/muted
/// when off, per the design tokens. The state is exposed as `aria-toggled`,
/// so a headless test asserts it through the snapshot's `checked()`; the
/// owner supplies the accessible label with `.aria_label(...)` at the call
/// site, since only it knows what the Toggle controls. The owner adds
/// `.test_support()` and a click handler; this atom stays presentational.
pub fn toggle(id: &'static str, on: bool) -> Stateful<Div> {
    let (track, knob, border) = if on {
        (colors::ACCENT, colors::TEXT_PRIMARY, colors::ACCENT)
    } else {
        (colors::RAISED, colors::TEXT_MUTED, colors::BORDER)
    };
    div()
        .id(id)
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .flex()
        .items_center()
        .flex_shrink_0()
        .w(px(34.))
        .h(px(18.))
        .px(px(2.))
        .rounded_full()
        .bg(rgba(track))
        .border_1()
        .border_color(rgba(border))
        .child(
            div()
                .w(px(14.))
                .h(px(14.))
                .rounded_full()
                .bg(rgba(knob))
                .ml(if on { px(16.) } else { px(0.) }),
        )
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
        .w_full()
        .min_w_0()
        .max_w_full()
        .px(px(12.))
        .py(px(10.))
        .rounded_md()
        .bg(rgba(bg))
        .text_color(rgba(fg))
        .text_size(px(12.))
        .line_height(px(16.8))
        .child(
            div()
                .flex_shrink_0()
                .text_size(px(16.))
                .child(IconName::TriangleAlert),
        )
        .child(div().flex_1().min_w_0().child(SharedString::from(message)))
}
