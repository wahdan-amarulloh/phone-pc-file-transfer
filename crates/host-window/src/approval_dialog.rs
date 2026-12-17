//! The Approval dialog as its own module (issue #108): the dialog's
//! rendering, its clock formatting helpers and its text constants.
//!
//! The dialog has no screen state of its own: it is a function of the
//! window's snapshot ([`crate::ObservedState`]) — the oldest pending Pairing
//! request fills the dialog, and everything else (the Approval state) comes
//! from the same observation. It renders like the three screen modules
//! (`screens/connection.rs`, `screens/password.rs`, `screens/settings.rs`),
//! with the rendering as an associated function on [`Shell`], following the
//! `adapter_label` precedent in `screens/connection.rs`.
//!
//! [`Shell::approve_pairing`] and [`Shell::deny_pairing`] moved here because
//! their only callers are the dialog's two buttons; [`Shell::toggle_approval`]
//! stays with the shell in `shell.rs` because it drives the sidebar's security
//! summary, which is not part of the dialog.

use crate::colors;
use crate::widgets::{self, Tone};
use crate::Shell;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::{
    div, px, rgba, AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use std::sync::Arc;

/// The Approval dialog's width, in pixels (docs/design/README.md, "Approval
/// dialog": "Dialog (440 px)").
const APPROVAL_DIALOG_WIDTH: f32 = 440.;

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

impl Shell {
    /// Approves the pending Pairing request with `pairing_request_id` through
    /// the control face (issue #85): the Device gains its Session, and the next
    /// observation round drops the request from the pending list, which
    /// dismisses the dialog. Deliberately no optimistic removal: the dialog
    /// follows the control face, so a request resolved elsewhere behaves
    /// exactly like one resolved here. A resolution that races another window
    /// or the expiry is already resolved then, and the dialog dismisses
    /// through the observation just the same, so the error stays unactionable.
    pub(crate) fn approve_pairing(&mut self, pairing_request_id: String, cx: &mut Context<Self>) {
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
    pub(crate) fn deny_pairing(&mut self, pairing_request_id: String, cx: &mut Context<Self>) {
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
    pub(crate) fn render_approval_dialog(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use crate::{SECURITY_SUMMARY_OFF, SECURITY_SUMMARY_ON, WINDOW_HEIGHT, WINDOW_WIDTH};
    use gpui_kit::test::{TestAppContextExt as _, TestWindowExt as _};
    use gpui_kit::{AppContext as _, TestAppContext};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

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
