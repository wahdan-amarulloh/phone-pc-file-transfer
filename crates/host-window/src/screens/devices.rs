//! The Devices screen as its own module (#49): the connected-Device rows with
//! their type, address, display name, Connected `StatusPill` and Rename/Revoke
//! actions, plus a waiting row for every pending Pairing request with
//! Deny/Approve (docs/design/README.md, "Devices").
//!
//! The screen owns only what the user's own actions drive: the inline rename
//! draft and its focus. Everything it lists comes from the window's snapshot
//! ([`crate::ObservedState`]): the connected Devices from the control face's
//! `connected_devices` (#79) and the waiting rows from the same pending
//! requests the Approval dialog shows (#78). Rename, Revoke, Approve and Deny
//! all go through the control face and the rows follow the next observation
//! round, never an optimistic write-back, so a request resolved elsewhere (the
//! dialog, the expiry) updates this list the same way.

use crate::colors;
use crate::widgets::{self, Tone};
use crate::Shell;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::{
    div, px, rgba, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use host_core::{ConnectedDevice, PendingPairingRequest};
use std::sync::Arc;

/// The Devices screen's title (docs/design/README.md, "Devices").
const DEVICES_TITLE: &str = "Devices";

/// The connected row's `StatusPill` label and tone (docs/design/README.md,
/// "Devices": "a status pill"; issue #49: `tone: success`).
const CONNECTED_PILL: &str = "Connected";

/// The waiting row's `StatusPill` label: the request has not resolved yet.
const WAITING_PILL: &str = "Waiting";

/// The row actions (docs/design/README.md, "Devices": "Rename/Revoke").
const RENAME_ACTION: &str = "Rename";
const REVOKE_ACTION: &str = "Revoke";

/// The waiting row's actions (docs/design/README.md, "Devices": "A waiting
/// Device shows Deny/Approve").
const DENY_ACTION: &str = "Deny";
const APPROVE_ACTION: &str = "Approve";

/// The inline rename form's actions.
const SAVE_ACTION: &str = "Save";
const CANCEL_ACTION: &str = "Cancel";

/// The kind labels the rows show (CONTEXT.md: Web Client, Companion App).
const WEB_CLIENT_KIND: &str = "Web Client";
const COMPANION_KIND: &str = "Companion App";

/// The `EmptyState` title and body while no Device is connected and no Pairing
/// request waits (docs/design/README.md, "Devices"; issue #49).
const EMPTY_TITLE: &str = "No devices yet";
const EMPTY_BODY: &str = "Devices appear here as they join, so you can rename or revoke them.";

/// The longest rename draft, so an absurd paste can never reach the control
/// face.
const RENAME_INPUT_MAX_LEN: usize = 64;

/// The row's kind label from the control face's `kind` (CONTEXT.md: a Device is
/// a Web Client or runs the Companion App).
fn kind_label(kind: &str) -> &'static str {
    if kind == "companion" {
        COMPANION_KIND
    } else {
        WEB_CLIENT_KIND
    }
}

/// The in-progress inline rename: which Device row is editing and the draft the
/// user is typing (issue #49).
struct RenameDraft {
    device_id: String,
    name: String,
}

/// The Devices screen's own state (#49): the inline rename draft and the
/// field's focus handle. The rows themselves are the snapshot's.
pub(crate) struct DevicesScreen {
    renaming: Option<RenameDraft>,
    rename_focus: FocusHandle,
}

impl DevicesScreen {
    /// Builds the screen idle: no row is editing.
    pub(crate) fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            renaming: None,
            rename_focus: cx.focus_handle(),
        }
    }

    /// Opens the inline rename for `device_id`, seeding the draft with the
    /// current display name and focusing the field (issue #49).
    fn open_rename(
        &mut self,
        device_id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Shell>,
    ) {
        self.renaming = Some(RenameDraft { device_id, name });
        self.rename_focus.focus(window, cx);
    }

    /// Closes the inline rename, whether it was saved or cancelled.
    fn close_rename(&mut self) {
        self.renaming = None;
    }

    /// The Device id and draft name the inline form would save, if one is open.
    fn rename_request(&self) -> Option<(String, String)> {
        self.renaming
            .as_ref()
            .map(|draft| (draft.device_id.clone(), draft.name.clone()))
    }

    /// Applies one keystroke to the rename draft: a backspace drops the last
    /// character, any other character with a `key_char` appends it up to
    /// [`RENAME_INPUT_MAX_LEN`]. Returns whether the draft changed.
    fn edit_name(&mut self, key: &str, key_char: Option<&str>) -> bool {
        let Some(draft) = self.renaming.as_mut() else {
            return false;
        };
        if key == "backspace" {
            return draft.name.pop().is_some();
        }
        match key_char {
            Some(character) if draft.name.len() < RENAME_INPUT_MAX_LEN => {
                draft.name.push_str(character);
                true
            }
            _ => false,
        }
    }
}

impl Shell {
    /// Opens the inline rename for one connected Device (issue #49).
    fn start_device_rename(
        &mut self,
        device_id: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.devices.open_rename(device_id, name, window, cx);
        cx.notify();
    }

    /// Closes the inline rename without changing anything (issue #49).
    fn cancel_device_rename(&mut self, cx: &mut Context<Self>) {
        self.devices.close_rename();
        cx.notify();
    }

    /// Saves the inline rename through the control face's `rename_device`
    /// (#79): the row's name follows the next observation round, and a later
    /// Session for the same Device reports the new name. A blank draft is
    /// refused here, so it never reaches the control face. A rename that races
    /// a revoke is already a no-op there, so the error stays unactionable and
    /// the form closes only on success.
    fn save_device_rename(&mut self, cx: &mut Context<Self>) {
        let Some((device_id, name)) = self.devices.rename_request() else {
            return;
        };
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            let renamed = host.lock().await.rename_device(&device_id, &name).is_ok();
            if renamed {
                let _ = this.update(cx, |this, cx| {
                    this.devices.close_rename();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Revokes one Device through the control face's `revoke_device` (#79):
    /// its Session ends, so the row leaves the connected list on the next
    /// observation round, and the Device must Pair (and, with Approval on, be
    /// approved) again to return.
    fn revoke_device(&mut self, device_id: String, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.host);
        cx.spawn(async move |_this, _cx| {
            let _ = host.lock().await.revoke_device(&device_id);
        })
        .detach();
    }

    /// The number of connected Devices the sidebar's Devices badge shows
    /// (#49): the snapshot's count, so it clears to no badge at zero. The
    /// sidebar renders the badge through this (`shell.rs`).
    pub(crate) fn connected_device_count(&self) -> u32 {
        self.observed.connected_devices.len() as u32
    }

    /// The connected Devices the observation poll last read from the control
    /// face (#49): the rows the Devices screen renders. A small test seam like
    /// [`Shell::pending_pairing_requests`].
    #[cfg(test)]
    pub fn connected_devices(&self) -> &[ConnectedDevice] {
        &self.observed.connected_devices
    }

    /// The Devices screen (docs/design/README.md, "Devices"; issue #49): the
    /// waiting rows, the connected rows and the empty state, all from the
    /// snapshot.
    pub(crate) fn render_devices(&self, cx: &mut Context<Self>) -> impl IntoElement {
        self.devices.render(
            &self.observed.pending_pairing_requests,
            &self.observed.connected_devices,
            cx,
        )
    }
}

impl DevicesScreen {
    /// The screen: its title and either the empty state or the rows. Waiting
    /// Devices come first because they need the Host user's decision; the
    /// connected rows follow.
    fn render(
        &self,
        pending: &[PendingPairingRequest],
        connected: &[ConnectedDevice],
        cx: &mut Context<Shell>,
    ) -> impl IntoElement {
        let empty = pending.is_empty() && connected.is_empty();

        let mut content = div()
            .id("devices-list")
            .test_support()
            .w(px(560.))
            .flex()
            .flex_col()
            .gap(px(8.));
        if empty {
            content = content.child(
                div()
                    .id("devices-empty-state")
                    .test_support()
                    .aria_label(EMPTY_TITLE)
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap(px(6.))
                    .p(px(24.))
                    .w_full()
                    .rounded_lg()
                    .bg(rgba(colors::SURFACE))
                    .border_1()
                    .border_color(rgba(colors::BORDER))
                    .child(
                        div()
                            .id("devices-empty-title")
                            .test_support()
                            .text_size(px(15.))
                            .text_color(rgba(colors::TEXT_PRIMARY))
                            .child(EMPTY_TITLE),
                    )
                    .child(
                        div()
                            .id("devices-empty-body")
                            .text_size(px(12.))
                            .text_color(rgba(colors::TEXT_MUTED))
                            .child(EMPTY_BODY),
                    ),
            );
        } else {
            for (index, request) in pending.iter().enumerate() {
                content = content.child(self.render_waiting_row(index, request, cx));
            }
            for (index, device) in connected.iter().enumerate() {
                content = content.child(self.render_connected_row(index, device, cx));
            }
        }

        div()
            .id("devices-screen")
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
                    .id("devices-title")
                    .test_support()
                    .aria_label(DEVICES_TITLE)
                    .text_size(px(18.))
                    .text_color(rgba(colors::TEXT_PRIMARY))
                    .child(DEVICES_TITLE),
            )
            .child(content)
    }

    /// The two text lines every row shows: the display name as the title and
    /// the kind plus the remote address as the subtitle (docs/design/README.md,
    /// component inventory: `ListRow` Title/Subtitle/Detail).
    fn render_row_text(
        &self,
        index: usize,
        id_prefix: &'static str,
        title: String,
        kind: &'static str,
        address: &str,
    ) -> impl IntoElement {
        let meta = format!("{kind} · {address}");
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .min_w_0()
            .child(
                div()
                    .id(SharedString::from(format!("{id_prefix}-name-{index}")))
                    .test_support()
                    .aria_label(SharedString::from(title.clone()))
                    .text_size(px(14.))
                    .text_color(rgba(colors::TEXT_PRIMARY))
                    .truncate()
                    .child(SharedString::from(title)),
            )
            .child(
                div()
                    .id(SharedString::from(format!("{id_prefix}-meta-{index}")))
                    .test_support()
                    .aria_label(SharedString::from(meta.clone()))
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_SECONDARY))
                    .truncate()
                    .child(SharedString::from(meta)),
            )
    }

    /// One `ListRow` for a waiting Pairing request (docs/design/README.md,
    /// "Devices": "A waiting Device shows Deny/Approve"): its label from the
    /// request's display name, its kind and address, a Waiting pill, and the
    /// two actions, which call the same control-face paths the Approval dialog
    /// uses (#48, #85).
    fn render_waiting_row(
        &self,
        index: usize,
        request: &PendingPairingRequest,
        cx: &mut Context<Shell>,
    ) -> impl IntoElement {
        let request_id = request.pairing_request_id.clone();
        let approve_id = request_id.clone();
        let name = request.display_name.clone();
        let kind = WEB_CLIENT_KIND;
        let address = request.remote_addr.clone();

        div()
            .id(SharedString::from(format!("waiting-row-{index}")))
            .test_support()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .w_full()
            .px(px(16.))
            .py(px(12.))
            .rounded_lg()
            .bg(rgba(colors::SURFACE))
            .border_1()
            .border_color(rgba(colors::BORDER))
            .child(self.render_row_text(index, "waiting", name, kind, &address))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(widgets::status_pill(
                        SharedString::from(format!("waiting-status-{index}")),
                        WAITING_PILL,
                        Tone::Warning,
                    ))
                    .child(
                        Button::new(SharedString::from(format!("waiting-deny-{index}")))
                            .secondary()
                            .label(DENY_ACTION)
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.deny_pairing(request_id.clone(), cx)
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("waiting-approve-{index}")))
                            .primary()
                            .label(APPROVE_ACTION)
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.approve_pairing(approve_id.clone(), cx)
                            })),
                    ),
            )
    }

    /// One `ListRow` for a connected Device (docs/design/README.md, "Devices"):
    /// the display name, the kind and address, a Connected pill, and Rename and
    /// Revoke. While this row is the one being renamed, the title becomes the
    /// inline draft field and the actions become Save and Cancel.
    fn render_connected_row(
        &self,
        index: usize,
        device: &ConnectedDevice,
        cx: &mut Context<Shell>,
    ) -> impl IntoElement {
        let editing = self
            .renaming
            .as_ref()
            .is_some_and(|draft| draft.device_id == device.device_id);
        let kind = kind_label(&device.kind);

        let mut row = div()
            .id(SharedString::from(format!("device-row-{index}")))
            .test_support()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .w_full()
            .px(px(16.))
            .py(px(12.))
            .rounded_lg()
            .bg(rgba(colors::SURFACE))
            .border_1()
            .border_color(rgba(colors::BORDER));

        if editing {
            let draft = self
                .renaming
                .as_ref()
                .map(|draft| draft.name.clone())
                .unwrap_or_default();
            let focus = self.rename_focus.clone();
            let field =
                widgets::text_field("device-rename-field", SharedString::from(draft), false)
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
                            match event.keystroke.key.as_str() {
                                "enter" => this.save_device_rename(cx),
                                "escape" => this.cancel_device_rename(cx),
                                key => {
                                    if this
                                        .devices
                                        .edit_name(key, event.keystroke.key_char.as_deref())
                                    {
                                        cx.notify();
                                    }
                                }
                            }
                        })
                    });
            row = row
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .min_w_0()
                        .flex_1()
                        .child(
                            self.render_row_text(
                                index,
                                "device",
                                device.display_name.clone(),
                                kind,
                                &device.remote_addr,
                            )
                            .into_any_element(),
                        )
                        .child(field),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(widgets::status_pill(
                            SharedString::from(format!("device-status-{index}")),
                            CONNECTED_PILL,
                            Tone::Success,
                        ))
                        .child(
                            Button::new(SharedString::from(format!(
                                "device-rename-cancel-{index}"
                            )))
                            .secondary()
                            .label(CANCEL_ACTION)
                            .on_click(
                                cx.listener(|this, _, _window, cx| this.cancel_device_rename(cx)),
                            ),
                        )
                        .child(
                            Button::new(SharedString::from(format!("device-rename-save-{index}")))
                                .primary()
                                .label(SAVE_ACTION)
                                .on_click(
                                    cx.listener(|this, _, _window, cx| this.save_device_rename(cx)),
                                ),
                        ),
                );
            return row;
        }

        let device_id = device.device_id.clone();
        let revoke_id = device.device_id.clone();
        let name = device.display_name.clone();
        row.child(self.render_row_text(index, "device", name.clone(), kind, &device.remote_addr))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(widgets::status_pill(
                        SharedString::from(format!("device-status-{index}")),
                        CONNECTED_PILL,
                        Tone::Success,
                    ))
                    .child(
                        Button::new(SharedString::from(format!("device-rename-{index}")))
                            .secondary()
                            .label(RENAME_ACTION)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_device_rename(
                                    device_id.clone(),
                                    name.clone(),
                                    window,
                                    cx,
                                )
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("device-revoke-{index}")))
                            .danger()
                            .label(REVOKE_ACTION)
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                this.revoke_device(revoke_id.clone(), cx)
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use gpui_kit::test::{TestAppContextExt as _, TestWindowExt as _};
    use gpui_kit::{AppContext as _, TestAppContext};
    use std::time::Duration;

    /// Starts the Host from the sidebar and returns its bound URL.
    fn start_host(
        cx: &mut TestAppContext,
        window: gpui_kit::AnyWindowHandle,
        shell: &crate::Entity<crate::Shell>,
    ) -> String {
        click_server_toggle(cx, window);
        wait_for_server_state(cx, shell, |state| state.is_running());
        cx.read(|cx| {
            shell
                .read(cx)
                .server_state()
                .url()
                .expect("the running Host reports its URL")
                .to_string()
        })
    }

    /// Clicks the Devices NavItem and renders the screen.
    fn open_devices(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle) {
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-devices", cx);
        })
        .unwrap();
    }

    /// A Web Client Pairing admitted immediately because Approval is off: the
    /// response carries a Session cookie, so the Device is connected.
    fn pair_admitted(
        runtime: &tokio::runtime::Runtime,
        host: &crate::SharedHost,
        url: &str,
    ) -> PairResponse {
        set_approval(runtime, host, false);
        let pair = post_pair(runtime, url);
        assert_eq!(pair.status, 200, "Approval is off, so the pair is admitted");
        assert!(
            pair.cookie.is_some(),
            "an admitted pair sets a Session cookie"
        );
        pair
    }

    /// A hosted Device renders one ListRow with its display name, its kind and
    /// address, a success Connected pill and the Rename/Revoke actions; the
    /// Devices nav badge shows the connected count (#49).
    #[gpui_kit::test]
    async fn connected_devices_render_rows_with_type_address_name_and_a_connected_pill(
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

        let url = start_host(cx, window, &shell);
        pair_admitted(&runtime, &host, &url);

        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            shell.read(cx).connected_devices().len() == 1
        })
        .await;
        let device = cx.read(|cx| shell.read(cx).connected_devices()[0].clone());
        assert_eq!(device.kind, "web", "the Web Client pair is a web Device");

        open_devices(cx, window);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert!(
                window.find("device-row-0").visible(),
                "the connected Device has a row"
            );
            assert_eq!(
                window.find("device-name-0").label(),
                Some(device.display_name.as_str()),
                "the row shows the display name"
            );
            assert_eq!(
                window.find("device-meta-0").label(),
                Some(format!("Web Client · {}", device.remote_addr).as_str()),
                "the row shows the kind and the address"
            );
            assert_eq!(
                window.find("device-status-0").label(),
                Some(CONNECTED_PILL),
                "the row carries the Connected pill"
            );
            assert!(
                window.find("device-rename-0").visible(),
                "the row offers Rename"
            );
            assert!(
                window.find("device-revoke-0").visible(),
                "the row offers Revoke"
            );
            assert_eq!(
                window.find("nav-devices-badge").label(),
                Some("1"),
                "the nav badge shows the connected count"
            );
            assert!(
                window.try_find("devices-empty-state").is_none(),
                "a connected Device hides the empty state"
            );
        })
        .unwrap();
    }

    /// Rename through the screen sets the display name through the control
    /// face: the row updates and a later `GET /api/session` for that Device
    /// returns the new name (#49).
    #[gpui_kit::test]
    async fn renaming_a_device_through_the_screen_updates_the_control_face_and_the_session(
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

        let url = start_host(cx, window, &shell);
        let pair = pair_admitted(&runtime, &host, &url);
        let cookie = pair
            .cookie
            .clone()
            .expect("the admitted pair carries a cookie");
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            shell.read(cx).connected_devices().len() == 1
        })
        .await;

        open_devices(cx, window);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("device-rename-0", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("device-rename-field", cx);
            // The field opens seeded with the current name; clear it first.
            let seeded = window
                .find("device-rename-field")
                .label()
                .map(str::len)
                .unwrap_or(0);
            for _ in 0..seeded {
                window.press("backspace", cx);
            }
            window.input("Kitchen Phone", cx);
            window.render_frame(cx);
            assert_eq!(
                window.find("device-rename-field").label(),
                Some("Kitchen Phone"),
                "the typed draft lands in the rename field"
            );
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("device-rename-save-0", cx);
        })
        .unwrap();

        cx.wait_for(window, Duration::from_secs(5), |window, _| {
            window.find("device-name-0").label() == Some("Kitchen Phone")
        })
        .await;
        assert_eq!(
            connected_devices(&runtime, &host),
            vec!["Kitchen Phone".to_string()],
            "the control face reports the renamed Device"
        );
        let (status, body) = get_session(&runtime, &url, &cookie);
        assert_eq!(status, 200, "the Device's Session is still live");
        assert_eq!(
            body["device"]["display_name"], "Kitchen Phone",
            "a later GET /api/session for the Device returns the new name"
        );
    }

    /// Revoke through the screen ends the Session: the row leaves the
    /// connected list, the Device's cookie is rejected and the nav badge is
    /// cleared (#49).
    #[gpui_kit::test]
    async fn revoking_a_device_through_the_screen_ends_its_session_and_the_row_leaves(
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

        let url = start_host(cx, window, &shell);
        let pair = pair_admitted(&runtime, &host, &url);
        let cookie = pair
            .cookie
            .clone()
            .expect("the admitted pair carries a cookie");
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            shell.read(cx).connected_devices().len() == 1
        })
        .await;

        open_devices(cx, window);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("device-revoke-0", cx);
        })
        .unwrap();

        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            shell.read(cx).connected_devices().is_empty()
        })
        .await;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("device-row-0").is_none(),
                "the revoked Device leaves the connected list"
            );
            assert!(
                window.find("devices-empty-state").visible(),
                "the screen returns to its empty state"
            );
            assert!(
                window.try_find("nav-devices-badge").is_none(),
                "the badge clears with the last Device"
            );
        })
        .unwrap();

        assert!(
            connected_devices(&runtime, &host).is_empty(),
            "the control face lists no Device"
        );
        let (status, _) = get_session(&runtime, &url, &cookie);
        assert_eq!(
            status, 401,
            "a revoked Device's cookie is rejected (docs/host-api.md §3, Revocation)"
        );
    }

    /// A pending Pairing request appears as a waiting row with Deny/Approve;
    /// clicking Approve resolves it through the control face, and the Device
    /// becomes a connected row (#49).
    #[gpui_kit::test]
    async fn a_pending_device_shows_a_waiting_row_whose_approve_resolves_the_request(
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

        let url = start_host(cx, window, &shell);
        // Approval is on (the default), so the pair is held.
        let pair = post_pair(&runtime, &url);
        assert_eq!(pair.status, 202);
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            !shell.read(cx).pending_pairing_requests().is_empty()
        })
        .await;
        let request = cx.read(|cx| shell.read(cx).pending_pairing_requests()[0].clone());

        open_devices(cx, window);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("waiting-name-0").label(),
                Some(request.display_name.as_str()),
                "the waiting row shows the request's display name"
            );
            assert_eq!(
                window.find("waiting-status-0").label(),
                Some(WAITING_PILL),
                "the waiting row carries a Waiting pill"
            );
            assert!(
                window.find("waiting-deny-0").visible(),
                "the waiting row offers Deny"
            );
            assert!(
                window.find("waiting-approve-0").visible(),
                "the waiting row offers Approve"
            );
        })
        .unwrap();

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("waiting-approve-0", cx);
        })
        .unwrap();

        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            shell.read(cx).pending_pairing_requests().is_empty()
                && shell.read(cx).connected_devices().len() == 1
        })
        .await;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("waiting-row-0").is_none(),
                "the resolved request leaves the waiting list"
            );
            assert!(
                window.find("device-row-0").visible(),
                "the approved Device becomes a connected row"
            );
        })
        .unwrap();
        assert_eq!(
            connected_devices(&runtime, &host).len(),
            1,
            "the control face admitted the Device"
        );
    }

    /// A pending Pairing request's waiting row offers Deny too: clicking it
    /// resolves the request with no Session (#49).
    #[gpui_kit::test]
    async fn a_waiting_rows_deny_resolves_the_request_without_a_session(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let (shell_under_test, host) = open_shell_window_with_host(cx);
        let TestShell {
            window,
            shell,
            runtime,
            _app_data,
        } = shell_under_test;

        let url = start_host(cx, window, &shell);
        let pair = post_pair(&runtime, &url);
        assert_eq!(pair.status, 202);
        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            !shell.read(cx).pending_pairing_requests().is_empty()
        })
        .await;

        open_devices(cx, window);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("waiting-deny-0", cx);
        })
        .unwrap();

        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            shell.read(cx).pending_pairing_requests().is_empty()
        })
        .await;
        assert!(
            connected_devices(&runtime, &host).is_empty(),
            "a denied Device gains no Session"
        );
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.find("devices-empty-state").visible(),
                "with the request resolved and no Device, the empty state shows"
            );
        })
        .unwrap();
    }
}
