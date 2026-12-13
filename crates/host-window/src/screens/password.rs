//! The password card as its own module (issue #104): the inline flow between
//! idle, setting and removing, the two entry drafts, the focused field and the
//! validation error, and the card's rendering
//! (docs/design/README.md, "Connection").
//!
//! The card owns what the user's own actions drive — the flow
//! ([`PasswordFlow`]), the two drafts, the focus handles and the error — and
//! exposes the transitions as methods; the [`Shell`] handlers call the card
//! and persist through the control face. The card renders from the window's
//! snapshot ([`crate::ObservedState`], issue #102): the pill follows the
//! observed `password_set`, never an optimistic write-back, so setting and
//! removing always go through the control face and the card follows what the
//! Host actually reports.

use crate::colors;
use crate::widgets::{self, Tone};
use crate::Shell;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::{
    div, px, rgba, AnyElement, Context, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _,
};
use std::sync::Arc;

/// The password card's title (docs/design/README.md, "Connection": settings
/// cards beside the QR card).
const PASSWORD_TITLE: &str = "Password";

/// The password card's status pill while no password is set.
const PASSWORD_UNSET_PILL: &str = "No password";

/// The password card's status pill while a password is set. `pub(crate)`
/// because the test harness's set-password helper waits for this exact label.
pub(crate) const PASSWORD_SET_PILL: &str = "Password set";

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
#[derive(Default)]
enum PasswordFlow {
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
#[derive(Clone, Copy)]
enum PasswordField {
    /// The "New password" field.
    Enter,
    /// The "Confirm password" field.
    Confirm,
}

/// The password card's own state (issue #104): the inline flow, the set form's
/// two drafts and its validation error, and the two fields' focus handles.
/// Everything the card only renders comes from the window's snapshot
/// ([`crate::ObservedState`]) instead.
pub(crate) struct PasswordCard {
    /// The inline flow the card shows on top of its set/unset state.
    flow: PasswordFlow,
    /// The set form's two drafts. Cleared on submit or cancel so no plaintext
    /// lingers beyond the input fields (issue #60).
    enter: String,
    confirm: String,
    /// The set form's validation error, if any.
    error: Option<&'static str>,
    /// The two fields' focus handles, so their keystrokes land on the drafts.
    enter_focus: FocusHandle,
    confirm_focus: FocusHandle,
}

impl PasswordCard {
    /// Builds the card idle: no inline panel, no drafts, no error.
    pub(crate) fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            flow: PasswordFlow::Idle,
            enter: String::new(),
            confirm: String::new(),
            error: None,
            enter_focus: cx.focus_handle(),
            confirm_focus: cx.focus_handle(),
        }
    }

    /// Opens the inline set-password form, clearing any prior drafts so a
    /// reopened form never echoes a prior plaintext (issue #60).
    fn open_set(&mut self) {
        self.flow = PasswordFlow::Set;
        self.clear_drafts();
    }

    /// Opens the inline remove-password confirmation, clearing any prior
    /// drafts and error so it opens from the same empty state as the set form.
    fn open_remove(&mut self) {
        self.flow = PasswordFlow::Remove;
        self.clear_drafts();
    }

    /// Closes either inline flow and clears the set form's drafts.
    fn cancel(&mut self) {
        self.flow = PasswordFlow::Idle;
        self.clear_drafts();
    }

    /// Applies one keystroke to the set form's `field`, clearing any stale
    /// validation error while keeping the drafts the user is still editing.
    /// Backspace drops the last character; any other character with a
    /// `key_char` appends it.
    fn edit(&mut self, field: PasswordField, key: &str, key_char: Option<&str>) {
        let target = match field {
            PasswordField::Enter => &mut self.enter,
            PasswordField::Confirm => &mut self.confirm,
        };
        if key == "backspace" {
            target.pop();
        } else if let Some(character) = key_char {
            target.push_str(character);
        }
        self.error = None;
    }

    /// Validates the set form's drafts and, on a match, hands the plaintext to
    /// the caller for the synchronous hashing-and-persist call (issue #56).
    /// The plaintext leaves the input fields only for that call; the drafts
    /// are cleared here, before the caller awaits, so no copy lingers in a
    /// field once the call returns (issue #60). An empty or mismatched pair is
    /// refused with its own message and `None`, so the caller never reaches
    /// the control face with it.
    pub(crate) fn submit(&mut self) -> Option<String> {
        if self.enter.is_empty() {
            self.error = Some(PASSWORD_EMPTY_ERROR);
            return None;
        }
        if self.enter != self.confirm {
            self.error = Some(PASSWORD_MISMATCH_ERROR);
            return None;
        }
        // The plaintext leaves the input fields here, handed to the caller by
        // value for the Host task; the drafts and the error are cleared
        // through the helper so the fields show nothing while the call runs.
        let password = std::mem::take(&mut self.enter);
        self.clear_drafts();
        Some(password)
    }

    /// Closes a stored set (issue #60): the card returns to its idle action
    /// with both drafts cleared so no plaintext lingers. The card's set state
    /// and the minted Pairing Token follow the snapshot on the next
    /// observation round (issues #60, #102).
    fn set_succeeded(&mut self) {
        self.flow = PasswordFlow::Idle;
        self.clear_drafts();
    }

    /// Reopens the form after a refused set (issue #60), with the save error
    /// showing so the user can retry. The drafts are already empty — `submit`
    /// cleared them before the call — so the reopened form starts blank.
    fn set_failed(&mut self) {
        self.flow = PasswordFlow::Set;
        self.error = Some(PASSWORD_SAVE_ERROR);
    }

    /// Closes a removed password (issue #56): the card returns to its idle
    /// action, and the card's unset state follows the snapshot on the next
    /// observation round (issue #102), which also sees the discarded Pairing
    /// Token (issue #58). The caller invokes this only after the control face
    /// accepted the removal; a refused one leaves the confirmation open, as
    /// before.
    fn finish_remove(&mut self) {
        self.flow = PasswordFlow::Idle;
    }

    /// Writes the no-lingering-plaintext invariant in one place: both drafts
    /// and any error are cleared together, so no write site can clear one
    /// draft and leave the other (issue #60). `edit` is the one deliberate
    /// error-write outside this helper: it clears a stale error while the
    /// user is still typing in the drafts.
    fn clear_drafts(&mut self) {
        self.enter.clear();
        self.confirm.clear();
        self.error = None;
    }
}

impl Shell {
    /// Opens the inline set-password form.
    fn open_password_form(&mut self, cx: &mut Context<Self>) {
        self.password.open_set();
        cx.notify();
    }

    /// Opens the inline remove-password confirmation.
    fn open_password_remove(&mut self, cx: &mut Context<Self>) {
        self.password.open_remove();
        cx.notify();
    }

    /// Closes either inline flow.
    fn cancel_password_flow(&mut self, cx: &mut Context<Self>) {
        self.password.cancel();
        cx.notify();
    }

    /// Applies one keystroke to the set form's `field`: the keystroke
    /// listener in the card's render checks the field's focus and then calls
    /// this handler, which forwards the keystroke's key and character to
    /// [`PasswordCard::edit`].
    fn handle_password_key(&mut self, field: PasswordField, key: &str, key_char: Option<&str>) {
        self.password.edit(field, key, key_char);
    }

    /// Validates the set form's drafts through the card and, on a match,
    /// hashes and persists the password through the control face's
    /// `set_password` (issue #56). The card hands over the plaintext and
    /// clears its drafts before the await, so no copy lingers in a field once
    /// the call returns; the card's set state and the minted Pairing Token
    /// follow on the next observation round (issues #60, #102).
    fn submit_password(&mut self, cx: &mut Context<Self>) {
        let Some(password) = self.password.submit() else {
            cx.notify();
            return;
        };
        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            let result = host.lock().await.set_password(&password);
            let _ = this.update(cx, |this, cx| {
                if result.is_ok() {
                    this.password.set_succeeded();
                } else {
                    this.password.set_failed();
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Removes the password through the control face's `clear_password`
    /// (issue #56); on success the card returns to its idle state (a refused
    /// removal leaves the confirmation open), and the card's unset state
    /// follows on the next observation round (issue #102), which also sees
    /// the discarded Pairing Token (issue #58).
    fn confirm_remove_password(&mut self, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            let removed = host.lock().await.clear_password();
            if removed.is_ok() {
                let _ = this.update(cx, |this, cx| {
                    this.password.finish_remove();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The password card (docs/design/README.md, "Connection"): its set/unset
    /// state read from the observation snapshot (issue #102), plus the inline
    /// set form or remove confirmation (issue #60). Sits below the
    /// adapter/port/address card in the same settings column.
    pub(crate) fn render_password_card(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let password_set = self.observed.password_set;
        self.password.render(password_set, cx)
    }
}

impl PasswordCard {
    /// The card: the title and status pill from the snapshot's `password_set`,
    /// the body that matches it, and the inline flow's panel.
    fn render(&self, password_set: bool, cx: &mut Context<Shell>) -> impl IntoElement {
        let (pill, tone) = if password_set {
            (PASSWORD_SET_PILL, Tone::Success)
        } else {
            (PASSWORD_UNSET_PILL, Tone::Neutral)
        };
        let body = if password_set {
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
                                    cx: &mut Context<Shell>| {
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
                        this.handle_password_key(
                            field,
                            event.keystroke.key.as_str(),
                            event.keystroke.key_char.as_deref(),
                        );
                        cx.notify();
                    })
                })
        };

        let action: AnyElement = match self.flow {
            PasswordFlow::Idle => {
                if password_set {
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
                let enter = SharedString::from(self.enter.clone());
                let confirm = SharedString::from(self.confirm.clone());
                let enter_field = build_password_input(
                    "password-enter-field",
                    PasswordField::Enter,
                    enter,
                    self.enter_focus.clone(),
                    cx,
                );
                let confirm_field = build_password_input(
                    "password-confirm-field",
                    PasswordField::Confirm,
                    confirm,
                    self.confirm_focus.clone(),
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
                if let Some(error) = self.error {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};
    use host_core::Host;
    use tempfile::TempDir;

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
}
