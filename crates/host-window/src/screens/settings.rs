//! The Settings screen as its own module (issue #105): the Shared Folders
//! card, the Receive Folder card and the Transfer limit card, with the
//! concurrency draft, its error and its focus (docs/design/README.md,
//! "Settings").
//!
//! The screen owns what the user's own actions drive — the concurrency draft
//! (the text the user is typing), its error and its focus — and the Shell
//! handlers call it and persist through the control face. Everything the
//! screen only renders comes from the window's snapshot
//! ([`crate::ObservedState`], issue #102): the Shared Folders list, the
//! Receive Folder and the concurrency limit all follow what the Host actually
//! reports, never an optimistic write-back, so adding, removing, choosing and
//! clearing go through the control face. The draft is re-seeded whenever the
//! observed limit changes; no snapshot value the screen renders is copied into
//! the screen as a lasting mirror. The one stored snapshot value is
//! `seeded_limit`, the draft's baseline: it must be kept so `seed_limit` can
//! tell whether the observed limit actually changed, letting an in-progress
//! draft survive the unrelated snapshot updates every observation round
//! brings (issue #102). There is no separate clear control: clearing the
//! Receive Folder happens through removing the Shared Folder it defaults
//! from, and both cards follow the snapshot.

use crate::colors;
use crate::widgets;
use crate::{Shell, MONO_FONT};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::{
    div, px, rgba, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use host_core::DEFAULT_CONCURRENCY;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The concurrency field's maximum length: two digits cover any useful limit
/// and keep an absurd draft from ever reaching the control face.
const CONCURRENCY_INPUT_MAX_LEN: usize = 2;

/// The Settings screen's title (docs/design/README.md, "Settings").
const SETTINGS_TITLE: &str = "Settings";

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

/// The error under the concurrency field when the limit could not be
/// persisted (issue #102): the draft reconciles to the limit the control
/// face actually reports.
const CONCURRENCY_SAVE_ERROR: &str = "The limit could not be saved.";

/// The General card's section label (docs/design/README.md, "Settings": the
/// last section in the column).
const GENERAL_TITLE: &str = "General";

/// The start-on-launch row's label (docs/design/README.md, "Settings": "the
/// start-on-launch toggle (off by default)"; issue #83).
const START_ON_LAUNCH_TITLE: &str = "Start on launch";

/// The Settings screen's own state (issue #105): the concurrency draft and
/// its validation error, and the concurrency field's focus handle. Everything
/// the screen only renders — the Shared Folders list, the Receive Folder and
/// the reported limit — comes from the window's snapshot
/// ([`crate::ObservedState`]) instead.
pub(crate) struct SettingsScreen {
    /// The concurrency field's text (issue #82): the draft the user is
    /// editing, re-seeded from the observed limit whenever that limit changes.
    concurrency_input: String,
    /// The concurrency limit the draft was last seeded from, so `seed_limit`
    /// re-seeds only when the observed limit actually changed (issue #102).
    seeded_limit: u32,
    /// The validation error under the concurrency field, if the draft is not
    /// a limit of at least 1.
    concurrency_error: Option<&'static str>,
    /// The concurrency field's focus handle, so its keystrokes land on the
    /// draft.
    concurrency_focus: FocusHandle,
}

impl SettingsScreen {
    /// Builds the screen with the concurrency draft seeded to the default
    /// limit (issue #82): the observation loop re-seeds it from the control
    /// face on its first round, so the poll is the only refresh path.
    pub(crate) fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            concurrency_input: DEFAULT_CONCURRENCY.to_string(),
            seeded_limit: DEFAULT_CONCURRENCY,
            concurrency_error: None,
            concurrency_focus: cx.focus_handle(),
        }
    }

    /// Re-seeds the concurrency draft from a control-face change (the
    /// observation loop's rule, issue #102): the draft follows only when the
    /// value it edits actually changed, so an invalid draft below 1 (the
    /// error case) survives the other snapshot changes.
    pub(crate) fn seed_limit(&mut self, limit: u32) {
        if limit == self.seeded_limit {
            return;
        }
        self.reset_limit(limit);
    }

    /// Writes the seed-and-draft invariant in one place: the draft's baseline
    /// and its text move together to `limit`, and the error is cleared, so
    /// neither write site can leave the pair out of step.
    fn reset_limit(&mut self, limit: u32) {
        self.seeded_limit = limit;
        self.concurrency_input = limit.to_string();
        self.concurrency_error = None;
    }

    /// Applies one keystroke to the concurrency draft: a backspace removes
    /// the last digit, a digit is appended while the draft is under
    /// [`CONCURRENCY_INPUT_MAX_LEN`], and anything else leaves the draft
    /// alone — so a non-digit never lands in the field and the cap holds at
    /// two digits (issue #82). The error under the field follows the edited
    /// draft at once: a draft that is not a limit of at least 1 shows
    /// [`CONCURRENCY_ERROR`], a valid one clears it. Returns whether the
    /// draft actually changed — a backspace on an empty draft is no change —
    /// so the caller persists and repaints only then, and a keystroke that
    /// edits nothing never rewrites the error.
    fn edit_limit(&mut self, key: &str, key_char: Option<&str>) -> bool {
        let edited = match (key, key_char) {
            ("backspace", _) => self.concurrency_input.pop().is_some(),
            (_, Some(character))
                if self.concurrency_input.len() < CONCURRENCY_INPUT_MAX_LEN
                    && character
                        .chars()
                        .all(|character| character.is_ascii_digit()) =>
            {
                self.concurrency_input.push_str(character);
                true
            }
            _ => false,
        };
        if edited {
            self.concurrency_error = if self.parsed_limit().is_some() {
                None
            } else {
                Some(CONCURRENCY_ERROR)
            };
        }
        edited
    }

    /// The limit the draft currently names, if it is a valid one: a `u32` of
    /// at least 1. The draft's whole validation rule, shared by the keystroke
    /// transition and the persistence step (issue #82).
    fn parsed_limit(&self) -> Option<u32> {
        self.concurrency_input
            .parse::<u32>()
            .ok()
            .filter(|limit| *limit >= 1)
    }

    /// Reconciles the draft to the limit the control face actually reports
    /// after a failed save and shows [`CONCURRENCY_SAVE_ERROR`] (issue #102):
    /// the field never claims a limit the Host does not hold.
    fn reconcile_limit_save(&mut self, limit: u32) {
        self.reset_limit(limit);
        self.concurrency_error = Some(CONCURRENCY_SAVE_ERROR);
    }
}

impl Shell {
    /// Runs the injected folder picker (issue #80) and, for a picked folder,
    /// adds it through the control face's `add_shared_folder`. The picker
    /// runs off the UI thread on the GPUI background executor (issue #123):
    /// the native dialog's blocking modal pump must not run inside a click
    /// handler, where the `App` is mutably borrowed — the pump lets the
    /// observation task run, and its `this.update` panics against that
    /// borrow. The task takes the picker out of the shell (so a second click
    /// during an open dialog is a no-op), returns it through `this.update`,
    /// and then adds the picked folder on the UI thread; a cancelled pick
    /// changes nothing. A duplicate pick is a control-face no-op
    /// (`add_shared_folder` already refuses to add the same canonical path
    /// twice). The cards follow on the next observation round, which also
    /// picks up the default Receive Folder a first add gives
    /// (issues #82, #102).
    fn pick_and_add_shared_folder(&mut self, cx: &mut Context<Self>) {
        let Some(picker) = self.folder_picker.take() else {
            return;
        };
        let host = Arc::clone(&self.host);
        let background = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            // The blocking dialog runs on a background thread; the task gets
            // the picker back so the shell keeps owning the seam.
            let (picker, picked) = background
                .spawn(async move {
                    let picked = picker.pick_folder();
                    (picker, picked)
                })
                .await;
            let picked = this
                .update(cx, |this, _cx| {
                    this.folder_picker = Some(picker);
                    picked
                })
                .ok()
                .flatten();
            if let Some(picked) = picked {
                let _ = host.lock().await.add_shared_folder(&picked);
            }
        })
        .detach();
    }

    /// Removes one Shared Folder through the control face's
    /// `remove_shared_folder`: removing the last folder drops the Receive
    /// Folder's default with it (issue #82), and both cards follow on the next
    /// observation round (issue #102). A removal that races another window is
    /// already a no-op there, so the error stays unactionable.
    fn remove_shared_folder(&mut self, folder: PathBuf, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.host);
        cx.spawn(async move |_this, _cx| {
            let _ = host.lock().await.remove_shared_folder(&folder);
        })
        .detach();
    }

    /// Runs the injected folder picker (issue #80) and, for a picked folder,
    /// sets the Receive Folder through the control face's
    /// `set_receive_folder(Some)`. Like `pick_and_add_shared_folder`, the
    /// picker runs off the UI thread on the background executor (issue #123):
    /// a native dialog's blocking pump must not re-enter the borrowed `App`.
    /// A cancelled pick changes nothing; the field follows the control face on
    /// the next observation round (issue #102).
    fn pick_and_set_receive_folder(&mut self, cx: &mut Context<Self>) {
        let Some(picker) = self.folder_picker.take() else {
            return;
        };
        let host = Arc::clone(&self.host);
        let background = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let (picker, picked) = background
                .spawn(async move {
                    let picked = picker.pick_folder();
                    (picker, picked)
                })
                .await;
            let picked = this
                .update(cx, |this, _cx| {
                    this.folder_picker = Some(picker);
                    picked
                })
                .ok()
                .flatten();
            if let Some(picked) = picked {
                let _ = host.lock().await.set_receive_folder(Some(&picked));
            }
        })
        .detach();
    }

    /// Applies the concurrency field's text to the limit when it is at least
    /// 1, persisting it through the control face's `set_concurrency`; an
    /// invalid draft is refused here — the keystroke transition already shows
    /// the error — so a value below 1 never reaches the control face (which
    /// refuses zero). When the save fails the screen reconciles to the limit
    /// the control face actually reports, so the field never claims a limit
    /// the Host does not hold (issue #102).
    fn apply_concurrency_input(&mut self, cx: &mut Context<Self>) {
        let Some(limit) = self.settings.parsed_limit() else {
            return;
        };
        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            let result = host.lock().await.set_concurrency(limit);
            if result.is_err() {
                // The save failed, so the control face still reports the last
                // valid limit: reconcile the draft to it instead of leaving
                // the typed value in the field.
                let _ = this.update(cx, |this, cx| {
                    this.settings
                        .reconcile_limit_save(this.observed.concurrency);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Flips the start-on-launch choice through the control face's
    /// `set_start_on_launch` (issue #83). Deliberately no optimistic flip:
    /// the Toggle follows on the next observation round-trip, mirroring
    /// [`Shell::toggle_approval`] and keeping a single notification path for
    /// the observed state.
    fn toggle_start_on_launch(&mut self, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.host);
        let start = !self.observed.start_on_launch;
        cx.spawn(async move |_this, _cx| {
            let _ = host.lock().await.set_start_on_launch(start);
        })
        .detach();
    }

    /// The Shared Folders the Settings card last rendered from (a small test
    /// seam, like `rendered_qr`): the list the observation poll last read from
    /// the control face (issues #81, #102). Exists only for this module's
    /// tests, which read the private `observed` state.
    #[cfg(test)]
    fn shared_folders(&self) -> &[PathBuf] {
        &self.observed.shared_folders
    }

    /// The Settings screen (docs/design/README.md, "Settings"; issue #81): the
    /// screen title and, first, the Shared Folders card, then the Receive
    /// Folder and Transfers cards (#82), then the General card (#83).
    pub(crate) fn render_settings(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        self.settings.render(
            &self.observed.shared_folders,
            self.observed.receive_folder.as_deref(),
            self.observed.start_on_launch,
            cx,
        )
    }
}

impl SettingsScreen {
    /// The screen: the title and the four cards in the column — Shared
    /// Folders, then Receive Folder, then Transfers, then General
    /// (docs/design/README.md, "Settings"). The cards render from the
    /// snapshot pieces the window passes in; the screen's own state is the
    /// concurrency draft.
    fn render(
        &self,
        shared_folders: &[PathBuf],
        receive_folder: Option<&Path>,
        start_on_launch: bool,
        cx: &mut Context<Shell>,
    ) -> impl IntoElement {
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
                    .child(Self::render_shared_folders_card(shared_folders, cx))
                    .child(Self::render_receive_folder_card(receive_folder, cx))
                    .child(self.render_concurrency_card(cx))
                    .child(self.render_general_card(start_on_launch, cx)),
            )
    }

    /// The Shared Folders card (docs/design/README.md, "Settings"; issue #81):
    /// one row per Shared Folder showing its canonical path with a Remove
    /// action, an empty state when none exist, and the "Add folder…" action
    /// behind the #80 picker seam. The list is the observation snapshot's
    /// (issue #102), so it stays the control face's.
    fn render_shared_folders_card(
        shared_folders: &[PathBuf],
        cx: &mut Context<Shell>,
    ) -> impl IntoElement {
        let empty = shared_folders.is_empty();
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
            let rows = shared_folders.iter().enumerate().map(|(index, folder)| {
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
                        Button::new(SharedString::from(format!("shared-folder-remove-{index}")))
                            .danger()
                            .label(REMOVE_FOLDER_ACTION)
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.remove_shared_folder(folder.clone(), cx)
                            })),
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

    /// The Receive Folder card (docs/design/README.md, "Settings"; issue #82):
    /// a mono TextField showing the observation snapshot's Receive Folder —
    /// the `<first Shared Folder>\Received` default while no choice is stored
    /// — or the coherent unset state while there is no Shared Folder and no
    /// choice either, plus the Browse… action behind the #80 picker seam.
    /// The value follows the control face on the next observation round
    /// (issue #102).
    fn render_receive_folder_card(
        receive_folder: Option<&Path>,
        cx: &mut Context<Shell>,
    ) -> impl IntoElement {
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
        card = match receive_folder {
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
    /// concurrency field applies the limit the control face reports —
    /// re-seeded from the observation snapshot on every limit change
    /// (issue #102) — editable with the port field's text-input pattern
    /// (focus, digits, validation); a draft below 1 shows the error and keeps
    /// the last valid limit.
    fn render_concurrency_card(&self, cx: &mut Context<Shell>) -> impl IntoElement {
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
                    this.settings.concurrency_focus.focus(window, cx);
                }))
                .on_key_down(cx.listener(
                    |this, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Shell>| {
                        if !this.settings.concurrency_focus.is_focused(window) {
                            return;
                        }
                        // A keystroke that edits nothing persists and repaints
                        // nothing, so a no-op backspace never rewrites the
                        // error (issue #102).
                        if this.settings.edit_limit(
                            event.keystroke.key.as_str(),
                            event.keystroke.key_char.as_deref(),
                        ) {
                            this.apply_concurrency_input(cx);
                            cx.notify();
                        }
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

    /// The General card (docs/design/README.md, "Settings"; issue #83): the
    /// screen's last card, holding the start-on-launch Toggle off by default.
    /// The Toggle renders the observation snapshot's value and sends each
    /// click through the control face; it follows the next observation round
    /// rather than flipping optimistically (issue #102).
    fn render_general_card(
        &self,
        start_on_launch: bool,
        cx: &mut Context<Shell>,
    ) -> impl IntoElement {
        div()
            .id("general-card")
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
                    .id("general-title")
                    .test_support()
                    .aria_label(GENERAL_TITLE)
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_SECONDARY))
                    .child(GENERAL_TITLE),
            )
            .child(
                div()
                    .id("start-on-launch-row")
                    .test_support()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .w_full()
                    .child(
                        div()
                            .id("start-on-launch-label")
                            .test_support()
                            .aria_label(START_ON_LAUNCH_TITLE)
                            .text_size(px(13.))
                            .text_color(rgba(colors::TEXT_PRIMARY))
                            .child(START_ON_LAUNCH_TITLE),
                    )
                    .child(
                        widgets::toggle("start-on-launch-toggle", start_on_launch)
                            .aria_label(START_ON_LAUNCH_TITLE)
                            .test_support()
                            .on_click(
                                cx.listener(|this, _, _window, cx| this.toggle_start_on_launch(cx)),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::folder_picker;
    use crate::test_support::*;
    use gpui_kit::test::{TestAppContextExt as _, TestWindowExt as _};
    use gpui_kit::{AppContext as _, TestAppContext};
    use host_core::Host;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;
    use tempfile::TempDir;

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

    /// A failed concurrency save must not leave the field claiming a limit the
    /// Host does not hold (issue #102): the control face keeps its last valid
    /// limit, so the draft reconciles to that value and the card explains the
    /// failure instead of showing the typed limit.
    #[gpui_kit::test]
    async fn a_failed_concurrency_save_reconciles_the_field_to_the_control_face(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            runtime,
            _app_data,
            ..
        } = shell_under_test;
        // Make every settings save fail: a directory occupies the settings
        // file's path, so the atomic rename cannot land.
        let app_data = _app_data.expect("the helper owns the app-data folder");
        std::fs::create_dir(app_data.path().join("settings.json"))
            .expect("the placeholder directory should be created");

        // Type a valid limit; the save below fails.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-settings", cx);
            window.render_frame(cx);
            window.click("concurrency-field", cx);
            window.press("backspace", cx);
            window.input("7", cx);
        })
        .unwrap();

        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window
                .try_find("concurrency-error")
                .and_then(|error| error.label().map(str::to_string))
                == Some(CONCURRENCY_SAVE_ERROR.to_string())
        })
        .await;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("concurrency-field").label(),
                Some("3"),
                "a failed save reconciles the field to the limit the control face reports"
            );
        })
        .unwrap();
        assert_eq!(
            runtime_concurrency(&runtime, &host),
            3,
            "the failed save leaves the control face's limit untouched"
        );
    }

    /// The regression guard for issue #123: the pick must not run inside the
    /// click handler, which holds a mutable `App` borrow (the old code called
    /// the blocking `rfd` dialog there, its nested message pump re-entered
    /// GPUI, and the observation task panicked). The picker records whether
    /// the click handler had already returned when it ran: the click returns
    /// before the pick only when the dialog runs off the click path. The
    /// whole flow still works — releasing the pick adds the folder.
    #[gpui_kit::test]
    async fn the_pick_runs_after_the_click_handler_returns(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let (_base, folder) = temp_subfolder("picked");

        // The picker records the click-handler flag's value when it runs and
        // answers the picked folder.
        let click_returned = Arc::new(AtomicBool::new(false));
        let observed = Arc::new(AtomicBool::new(false));
        let picked = folder.clone();
        let click_flag = Arc::clone(&click_returned);
        let observed_flag = Arc::clone(&observed);
        let picker: Box<dyn folder_picker::FolderPicker> = Box::new(move || {
            observed_flag.store(true, Ordering::SeqCst);
            let after_the_handler = click_flag.load(Ordering::SeqCst);
            observed_flag.store(after_the_handler, Ordering::SeqCst);
            Some(picked.clone())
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

        // Click Add folder…: the handler returns at once (the test thread is
        // back here), and only then does the pick run — off the click path.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("shared-folders-add", cx);
        })
        .unwrap();
        // The click handler has returned; anything the picker records from
        // here on must see this.
        click_returned.store(true, Ordering::SeqCst);

        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.try_find("shared-folder-row-0").is_some()
        })
        .await;

        assert!(
            observed.load(Ordering::SeqCst),
            "the pick ran only after the click handler returned (issue #123)"
        );
        let canonical = dunce::canonicalize(&folder).expect("the picked folder exists");
        assert_eq!(
            runtime_shared_folders(&runtime, &host),
            vec![canonical],
            "the picked folder still lands on the control face"
        );
    }
}
