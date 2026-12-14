//! The Connection screen as its own module (issue #103): the adapter picker,
//! the port field with its two messages, the address line and the QR card with
//! its Regenerate control (docs/design/README.md, "Connection").
//!
//! The screen owns what it shows and how it validates input. It renders from
//! the window's snapshot ([`crate::ObservedState`], issue #102) and persists
//! through the control face. The state the user's own actions drive lives
//! here — the adapter menu's open flag, the port draft (the text the user is
//! typing), its error and focus, and the QR the last render drew — with the
//! port draft re-seeded whenever the observed preferred port changes. No
//! snapshot value the screen *renders* is copied into the screen as a lasting
//! mirror. The one stored snapshot value is `seeded_port`, the port draft's
//! baseline: it must be kept so `seed_port` can tell whether the observed
//! preferred port actually changed, letting an in-progress draft survive the
//! unrelated snapshot updates every observation round brings (issue #102).

use crate::colors;
use crate::qr;
use crate::widgets;
use crate::{NetworkAdapter, Shell};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::{
    div, px, rgba, AnyElement, Context, FocusHandle, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _, Window,
};
use host_core::DEFAULT_PORT;
use std::sync::Arc;

/// The port field's maximum length, enough for `65535`.
const PORT_INPUT_MAX_LEN: usize = 5;

/// The error shown under the port field when its text is not a valid port.
const PORT_ERROR: &str = "Port must be a number between 1 and 65535.";

/// The error under the port field when the preferred port could not be
/// persisted (issue #102): the draft reconciles to the port the control face
/// actually reports.
const PORT_SAVE_ERROR: &str = "The port could not be saved.";

/// The helper note under the port field.
const PORT_NOTE: &str = "Applies on the next Start.";

/// The Connection screen's QR card title (docs/design/README.md, "Connection").
const QR_TITLE: &str = "QR code";

/// The caption under the QR: it encodes the bare address when no password is
/// set, or the address plus a Pairing Token when one is (issue #61).
const QR_NOTE: &str = "Scan with a phone camera to open the address.";

/// The single-use expiry note shown beside the QR while a password is set
/// (docs/design/README.md, "Connection": "a QR card with Regenerate and a
/// single-use expiry note"). It states the Pairing Token's rules from
/// docs/host-api.md §3 and what Regenerate does (issue #61).
const QR_EXPIRY_NOTE: &str = "Single-use code. It expires after 2 minutes; Regenerate replaces it.";

/// The Regenerate control's label (docs/design/README.md, "Connection").
const QR_REGENERATE: &str = "Regenerate";

/// The note shown in place of the QR while the Host is stopped.
const QR_UNAVAILABLE: &str = "Start the server to show the QR code.";

/// The Connection screen's own state (issue #103): the adapter menu, the port
/// draft and its validation error, the port field's focus, and the QR the last
/// render drew. Everything the screen only reads comes from the window's
/// snapshot ([`crate::ObservedState`]) instead.
pub(crate) struct ConnectionScreen {
    /// Whether the adapter picker's menu is open.
    adapter_menu_open: bool,
    /// The port field's text (issue #45): the draft the user is editing,
    /// re-seeded from the observed preferred port whenever that port changes.
    port_input: String,
    /// The preferred port the draft was last seeded from, so `seed_port`
    /// re-seeds only when the observed port actually changed (issue #102).
    seeded_port: u16,
    /// The validation error under the port field, if the draft is not a port.
    port_error: Option<&'static str>,
    /// The port field's focus handle, so its keystrokes land on the draft.
    port_focus: FocusHandle,
    /// The QR the Connection screen last rendered: the payload and matrix the
    /// card drew, re-encoded from the QR payload (the composed URL plus any
    /// Pairing Token) on every render so it always matches what the card shows.
    /// `None` while stopped. Read by the headless test through
    /// [`Shell::rendered_qr`].
    rendered_qr: Option<qr::QrEncoding>,
}

impl ConnectionScreen {
    /// Builds the screen with the port draft seeded to the default port
    /// (issue #45): the observation loop re-seeds it from the control face on
    /// its first round, so the poll is the only refresh path.
    pub(crate) fn new(cx: &mut Context<Shell>) -> Self {
        Self {
            adapter_menu_open: false,
            port_input: DEFAULT_PORT.to_string(),
            seeded_port: DEFAULT_PORT,
            port_error: None,
            port_focus: cx.focus_handle(),
            rendered_qr: None,
        }
    }

    /// The QR code the screen last rendered (a small test seam): its payload
    /// and module matrix, or `None` while the Host is stopped.
    #[cfg(test)]
    pub(crate) fn rendered_qr(&self) -> Option<&qr::QrEncoding> {
        self.rendered_qr.as_ref()
    }

    /// Re-seeds the port draft from a control-face change (the observation
    /// loop's rule, issue #102): the draft follows only when the value it
    /// edits actually changed, so an invalid draft below 1 (the error case)
    /// survives the other snapshot changes.
    pub(crate) fn seed_port(&mut self, preferred_port: u16) {
        if preferred_port == self.seeded_port {
            return;
        }
        self.reset_port(preferred_port);
    }

    /// Writes the seed-and-draft invariant in one place: the draft's baseline
    /// and its text move together to `port`, and the error is cleared, so
    /// neither write site can leave the pair out of step.
    fn reset_port(&mut self, port: u16) {
        self.seeded_port = port;
        self.port_input = port.to_string();
        self.port_error = None;
    }

    /// The port the draft currently names, if it is a valid one: a `u16`
    /// above zero. The draft's whole validation rule, shared by the keystroke
    /// transition, the persistence step and the next Start's bind (issue #45).
    fn parsed_port(&self) -> Option<u16> {
        self.port_input.parse::<u16>().ok().filter(|port| *port > 0)
    }

    /// Applies one keystroke to the port draft: a backspace removes the last
    /// digit, a digit is appended while the draft is under
    /// [`PORT_INPUT_MAX_LEN`], and anything else leaves the draft alone — so
    /// a non-digit never lands in the field and the cap holds at five digits,
    /// enough for `65535` (issue #45). The error under the field follows the
    /// edited draft at once: a draft that is not a valid port shows
    /// [`PORT_ERROR`], a valid one clears it. Returns whether the draft
    /// actually changed — a backspace on an empty draft is no change — so
    /// the caller persists and repaints only then, and a keystroke that
    /// edits nothing never rewrites the error.
    fn edit_port(&mut self, key: &str, key_char: Option<&str>) -> bool {
        let edited = match (key, key_char) {
            ("backspace", _) => self.port_input.pop().is_some(),
            (_, Some(character))
                if self.port_input.len() < PORT_INPUT_MAX_LEN
                    && character
                        .chars()
                        .all(|character| character.is_ascii_digit()) =>
            {
                self.port_input.push_str(character);
                true
            }
            _ => false,
        };
        if edited {
            self.port_error = if self.parsed_port().is_some() {
                None
            } else {
                Some(PORT_ERROR)
            };
        }
        edited
    }

    /// The port the next Start binds (issue #45): the draft's port when it is
    /// a valid one — the click may land before the draft's own persistence
    /// and observation round — and `fallback`, the snapshot's preferred port,
    /// otherwise (issue #102).
    pub(crate) fn pending_port(&self, fallback: u16) -> u16 {
        self.parsed_port().unwrap_or(fallback)
    }

    /// Reconciles the draft to the port the control face actually reports
    /// after a failed save and shows [`PORT_SAVE_ERROR`] (issue #102): the
    /// field never claims a port the Host does not hold.
    fn reconcile_port_save(&mut self, preferred_port: u16) {
        self.reset_port(preferred_port);
        self.port_error = Some(PORT_SAVE_ERROR);
    }

    /// Opens or closes the adapter picker's menu.
    fn toggle_menu(&mut self) {
        self.adapter_menu_open = !self.adapter_menu_open;
    }

    /// Closes the adapter picker's menu.
    fn close_menu(&mut self) {
        self.adapter_menu_open = false;
    }

    /// Stores the QR the last render drew, for the headless test to compare
    /// against a freshly encoded payload.
    fn store_rendered_qr(&mut self, qr: Option<qr::QrEncoding>) {
        self.rendered_qr = qr;
    }
}

impl Shell {
    /// Opens or closes the Connection screen's adapter picker.
    fn toggle_adapter_menu(&mut self, cx: &mut Context<Self>) {
        if !self.connection.adapter_menu_open {
            // Opening the menu can change what it should show, so the next
            // round re-reads the adapter values instead of waiting out the
            // slow adapter cadence (issue #102).
            self.request_adapter_refresh();
        }
        self.connection.toggle_menu();
        cx.notify();
    }

    /// Selects an adapter in the picker: it is persisted by the adapter's IPv4
    /// identity so a relaunch re-selects it even if the adapter order changed
    /// (issue #45). Deliberately no optimistic selection or URL rewrite: the
    /// picker's shown selection and the composed URL follow the control face on
    /// the next observation round (issue #102). Changing the selection only
    /// recomposes the URL for the running Host; the bind never changes.
    fn select_adapter(&mut self, adapter: NetworkAdapter, cx: &mut Context<Self>) {
        self.connection.close_menu();
        let host = Arc::clone(&self.host);
        let ipv4 = adapter.ipv4;
        cx.spawn(async move |this, cx| {
            // Best-effort: the selection persists; a failed write leaves the
            // previous selection in place, and the next observation round
            // reconciles the picker either way.
            let _ = host.lock().await.set_selected_adapter(Some(ipv4));
            // The selection (and with it the composed URL) changed on the
            // control face, so the next round re-reads the adapter values at
            // once rather than waiting out the slow cadence (issue #102).
            let _ = this.update(cx, |this, _cx| this.request_adapter_refresh());
        })
        .detach();
        cx.notify();
    }

    /// Persists the port draft through the control face's `set_preferred_port`
    /// when it names a valid port (issue #45); an invalid draft keeps the last
    /// valid port and the error the keystroke transition already set. When the
    /// save fails the screen reconciles to the port the control face actually
    /// reports, so the field never claims a port the Host does not hold
    /// (issue #102).
    fn persist_port(&mut self, cx: &mut Context<Self>) {
        let Some(port) = self.connection.parsed_port() else {
            return;
        };
        let host = Arc::clone(&self.host);
        cx.spawn(async move |this, cx| {
            let result = host.lock().await.set_preferred_port(Some(port));
            if result.is_err() {
                let _ = this.update(cx, |this, cx| {
                    this.connection
                        .reconcile_port_save(this.observed.preferred_port);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// The Connection screen's address text: the selected adapter's URL on the
    /// running Host, or "Not running" while stopped.
    fn connection_address(&self) -> String {
        match &self.observed.connection_url {
            Some(url) => url.clone(),
            None if self.server.is_running() => "No adapter".to_string(),
            None => "Not running".to_string(),
        }
    }

    /// The text the QR encodes (issue #61): the composed URL plus the observed
    /// Pairing Token (`?pair_token=…`) while a password is set, and the bare
    /// URL otherwise (docs/host-api.md §3). The token is whatever the
    /// observation poll last read from the control face, and the loop re-reads
    /// `pairing_token()` every round (issue #102): once the token is spent or
    /// expired the control face reports `None` and the QR drops back to the
    /// bare URL on the next round — unlike the #61 behaviour, where the window
    /// held a cached token until Regenerate replaced it. `None` while stopped,
    /// when there is no URL to encode.
    fn qr_payload(&self) -> Option<String> {
        let url = self.observed.connection_url.as_deref()?;
        match &self.observed.pairing_token {
            Some(token) if self.observed.password_set => {
                Some(format!("{url}?pair_token={}", token.token))
            }
            _ => Some(url.to_string()),
        }
    }

    /// Replaces the QR's Pairing Token through the control face's
    /// `regenerate_pairing_token` (issue #58), which invalidates the previous
    /// value host-side immediately. The QR re-renders with the fresh token on
    /// the next observation round (issues #61, #102). The old scan stops
    /// working; the fresh scan joins.
    fn regenerate_qr_token(&mut self, cx: &mut Context<Self>) {
        let host = Arc::clone(&self.host);
        cx.spawn(async move |_this, _cx| {
            let _ = host.lock().await.regenerate_pairing_token();
        })
        .detach();
    }

    /// A dropdown label for `adapter`: its friendly name and IPv4 address.
    fn adapter_label(adapter: &NetworkAdapter) -> SharedString {
        SharedString::from(format!("{} ({})", adapter.name, adapter.ipv4))
    }

    /// The Connection screen: the adapter / port / address settings card and the
    /// password card beside the QR card (docs/design/README.md, "Connection").
    /// The Approval card is a later ticket; the password card is #60 and the
    /// pairing-token QR is #61.
    pub(crate) fn render_connection(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        // Re-encode the QR payload on every render, so the QR tracks the
        // adapter and port (#44) and the observed Pairing Token: the address
        // plus `?pair_token=…` while a password is set and the snapshot holds
        // a token, the bare URL otherwise. The observation loop re-reads
        // `pairing_token()` each round, so once the token is spent or expires
        // the next round's snapshot has `None` and the QR falls back to the
        // bare URL (issue #102); it no longer keeps a cached token until
        // Regenerate, as #61 did. `None` while stopped hides the code. Stored
        // for the headless test to compare against a freshly encoded payload.
        let qr = self
            .qr_payload()
            .as_deref()
            .and_then(qr::QrEncoding::encode);
        self.connection.store_rendered_qr(qr.clone());

        let port_input = self.connection.port_input.clone();
        let port_error = self.connection.port_error;
        let address = self.connection_address();
        let picker_value = self
            .observed
            .selected_adapter
            .as_ref()
            .map(Self::adapter_label)
            .unwrap_or_else(|| SharedString::from("No adapter"));
        let open = self.connection.adapter_menu_open;
        let selected_ipv4 = self.observed.selected_adapter.as_ref().map(|a| a.ipv4);

        let port_field = div()
            .id("port-field-row")
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                widgets::text_field("port-field", SharedString::from(port_input), true)
                    .test_support()
                    .track_focus(&self.connection.port_focus)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.connection.port_focus.focus(window, cx);
                    }))
                    .on_key_down(cx.listener(
                        |this,
                         event: &KeyDownEvent,
                         window: &mut Window,
                         cx: &mut Context<Self>| {
                            if !this.connection.port_focus.is_focused(window) {
                                return;
                            }
                            if this.connection.edit_port(
                                event.keystroke.key.as_str(),
                                event.keystroke.key_char.as_deref(),
                            ) {
                                this.persist_port(cx);
                                cx.notify();
                            }
                        },
                    )),
            );
        let port_field = match port_error {
            Some(error) => port_field
                .child(
                    div()
                        .id("port-error")
                        .test_support()
                        .aria_label(error)
                        .text_size(px(12.))
                        .text_color(rgba(colors::DANGER))
                        .child(error),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(colors::TEXT_MUTED))
                        .child(PORT_NOTE),
                ),
            None => port_field.child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_MUTED))
                    .child(PORT_NOTE),
            ),
        };

        let options = open.then(|| {
            self.observed
                .adapters
                .iter()
                .map(|adapter| {
                    let adapter = adapter.clone();
                    let selected = selected_ipv4 == Some(adapter.ipv4);
                    widgets::dropdown_option(
                        SharedString::from(format!("adapter-option-{}", adapter.index)),
                        Self::adapter_label(&adapter),
                        selected,
                    )
                    .test_support()
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.select_adapter(adapter.clone(), cx)
                    }))
                })
                .collect::<Vec<_>>()
        });

        div()
            .id("connection-screen")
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
                    .text_size(px(18.))
                    .text_color(rgba(colors::TEXT_PRIMARY))
                    .child("Connection"),
            )
            .child(
                div()
                    .id("connection-cards")
                    .flex()
                    .items_start()
                    .gap(px(16.))
                    .child(
                        div()
                            .id("connection-settings-column")
                            .test_support()
                            .w(px(480.))
                            .flex()
                            .flex_col()
                            .gap(px(16.))
                            .child(
                                div()
                                    .id("connection-card")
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
                                            .id("connection-adapter-row")
                                            .flex()
                                            .flex_col()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(rgba(colors::TEXT_SECONDARY))
                                                    .child("Adapter"),
                                            )
                                            .child(
                                                widgets::dropdown(
                                                    "adapter-picker",
                                                    picker_value,
                                                    open,
                                                )
                                                .test_support()
                                                .on_click(cx.listener(|this, _, _window, cx| {
                                                    this.toggle_adapter_menu(cx)
                                                })),
                                            )
                                            .children(options.unwrap_or_default()),
                                    )
                                    .child(
                                        div()
                                            .id("connection-port-row")
                                            .flex()
                                            .flex_col()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(rgba(colors::TEXT_SECONDARY))
                                                    .child("Port"),
                                            )
                                            .child(port_field),
                                    )
                                    .child(
                                        div()
                                            .id("connection-address-row")
                                            .flex()
                                            .flex_col()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .text_size(px(12.))
                                                    .text_color(rgba(colors::TEXT_SECONDARY))
                                                    .child("Address"),
                                            )
                                            .child(
                                                widgets::text_field(
                                                    "connection-url",
                                                    SharedString::from(address),
                                                    true,
                                                )
                                                .test_support(),
                                            ),
                                    ),
                            )
                            .child(self.render_password_card(cx)),
                    )
                    .child(self.render_qr_card(qr, cx)),
            )
    }

    /// The QR card beside the settings card (docs/design/README.md,
    /// "Connection"): the composed URL's QR, or an unavailable note while
    /// stopped. While a password is set the card also carries the Regenerate
    /// control and the single-use expiry note (issue #61); with no password
    /// there is no Pairing Token to regenerate, so both are absent.
    fn render_qr_card(
        &self,
        qr: Option<qr::QrEncoding>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let body: AnyElement = match qr {
            Some(encoding) => div()
                .id("connection-qr-code")
                .test_support()
                .size(px(qr::AREA_SIZE))
                .child(qr::square(encoding))
                .into_any_element(),
            None => div()
                .id("connection-qr-unavailable")
                .test_support()
                .aria_label(QR_UNAVAILABLE)
                .flex()
                .items_center()
                .justify_center()
                .size(px(qr::AREA_SIZE))
                .p(px(16.))
                .rounded_md()
                .border_1()
                .border_color(rgba(colors::BORDER))
                .text_size(px(12.))
                .text_color(rgba(colors::TEXT_MUTED))
                .child(QR_UNAVAILABLE)
                .into_any_element(),
        };

        // The token-only controls appear exactly while a password is set: the
        // expiry note states the Pairing Token's rules and Regenerate swaps the
        // token the QR carries (issue #61).
        let token_controls = self.observed.password_set.then(|| {
            div()
                .id("qr-token-controls")
                .test_support()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    div()
                        .id("qr-expiry-note")
                        .test_support()
                        .aria_label(QR_EXPIRY_NOTE)
                        .flex()
                        .items_start()
                        .gap(px(6.))
                        .text_size(px(12.))
                        .text_color(rgba(colors::TEXT_MUTED))
                        .child(IconName::Info)
                        .child(QR_EXPIRY_NOTE),
                )
                .child(
                    Button::new("qr-regenerate")
                        .secondary()
                        .label(QR_REGENERATE)
                        .icon(IconName::RefreshCw)
                        .on_click(cx.listener(|this, _, _window, cx| this.regenerate_qr_token(cx))),
                )
        });

        let mut card = div()
            .id("connection-qr-card")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(12.))
            .p(px(16.))
            .rounded_lg()
            .bg(rgba(colors::SURFACE))
            .border_1()
            .border_color(rgba(colors::BORDER))
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_SECONDARY))
                    .child(QR_TITLE),
            )
            .child(body)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgba(colors::TEXT_MUTED))
                    .child(QR_NOTE),
            );
        if let Some(controls) = token_controls {
            card = card.child(controls);
        }
        card
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::*;
    use crate::{ServerState, SharedHost, ADAPTER_OBSERVATION_ROUNDS};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AppContext as _, TestAppContext};
    use host_core::Host;
    use std::sync::atomic::Ordering;
    use std::sync::Arc;
    use tempfile::TempDir;
    use tokio::sync::Mutex;

    #[gpui_kit::test]
    fn the_connection_screen_defaults_to_the_private_lan_adapter_and_updates_the_url_on_change(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_adapters(
            cx,
            adapters(&[(1, "Ethernet", "192.168.1.5"), (5, "vEthernet", "10.0.0.2")]),
        );

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();

        // The adapter list loads through the control face; the private-LAN
        // adapter with the lowest index (Ethernet, not vEthernet) is default.
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("Ethernet (192.168.1.5)".to_string())
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("port-field").label(),
                Some("45152"),
                "the port field shows the preferred port"
            );
            assert_eq!(
                window.find("connection-url").label(),
                Some("Not running"),
                "a stopped Host reads Not running"
            );
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });

        let bound_port = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .trim_start_matches("http://192.168.1.5:")
                    .to_string()
            })
            .unwrap();
        assert!(
            !bound_port.is_empty(),
            "the URL carries the actually bound port"
        );

        // Open the picker and select the other adapter, while the Host runs.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("adapter-picker", cx);
        })
        .unwrap();

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("adapter-picker").expanded(),
                Some(true),
                "the picker opens"
            );
            assert_eq!(
                window.find("adapter-option-1").label(),
                Some("Ethernet (192.168.1.5)"),
                "the injected adapters are listed"
            );
            assert_eq!(
                window.find("adapter-option-5").label(),
                Some("vEthernet (10.0.0.2)")
            );
            window.click("adapter-option-5", cx);
        })
        .unwrap();

        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://10.0.0.2:"))
        });

        let new_url = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();
        assert_eq!(
            new_url,
            format!("http://10.0.0.2:{bound_port}"),
            "the URL updates to the other adapter on the same bound port"
        );

        assert!(
            cx.read(|cx| shell.read(cx).server_state().is_running()),
            "changing the adapter never restarts the Host"
        );
        assert!(
            std::net::TcpStream::connect(("127.0.0.1", bound_port.parse::<u16>().unwrap())).is_ok(),
            "the same Host still answers on the same bound port"
        );
    }

    #[gpui_kit::test]
    fn a_changed_port_applies_on_the_next_start_and_the_url_shows_the_bound_port(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_adapters(cx, adapters(&[(1, "Ethernet", "192.168.1.5")]));

        // Discover a free port and keep it occupied, so the Host must fall
        // back to the next port upward on the first Start.
        let occupied = std::net::TcpListener::bind("0.0.0.0:0")
            .expect("the dummy listener holds a free preferred port");
        let preferred = occupied
            .local_addr()
            .expect("the dummy listener reports its address")
            .port();

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                .is_some_and(|label| label.starts_with("Ethernet ("))
        });

        // Focus the port field, clear it and type the occupied preferred port.
        let digits = preferred.to_string();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("port-field", cx);
            for _ in 0..5 {
                window.press("backspace", cx);
            }
            window.input(&digits, cx);
        })
        .unwrap();

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("port-field").label(),
                Some(digits.as_str()),
                "the port field shows the typed port"
            );
            assert_eq!(
                window.find("connection-url").label(),
                Some("Not running"),
                "typing a port does not rebind or start anything"
            );
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        // The URL reflects the actually bound port, which fell back from the
        // occupied preferred port, while the port field still shows it.
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });
        let (field_port, url_port) = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let url_port = window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .trim_start_matches("http://192.168.1.5:")
                    .to_string();
                let field_port = window
                    .find("port-field")
                    .label()
                    .expect("the port is shown")
                    .to_string();
                (field_port, url_port)
            })
            .unwrap();
        assert_eq!(
            field_port, digits,
            "the port field keeps the preferred port"
        );
        assert_ne!(
            url_port, field_port,
            "the URL shows the fallback port, not the occupied preferred port"
        );
        assert!(url_port.parse::<u16>().unwrap() > preferred);
        assert!(
            std::net::TcpStream::connect(("127.0.0.1", url_port.parse::<u16>().unwrap())).is_ok(),
            "the Host answers on the bound port shown in the URL"
        );

        // Stop, free the preferred port and start again: the next Start takes
        // the changed port, not the default.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Stopped));
        drop(occupied);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));

        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                == Some(format!("http://192.168.1.5:{preferred}"))
        });
    }

    #[gpui_kit::test]
    fn an_invalid_port_shows_an_error_and_a_valid_port_clears_it(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_adapters(cx, adapters(&[(1, "Ethernet", "192.168.1.5")]));

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                .is_some_and(|label| label.starts_with("Ethernet ("))
        });

        let retype = |cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, digits: &str| {
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.click("port-field", cx);
                for _ in 0..5 {
                    window.press("backspace", cx);
                }
                window.input(digits, cx);
            })
            .unwrap();
        };

        // 0 is below the valid range: the error shows. The preferred port
        // keeps tracking the last valid draft, so the invalid one never
        // applies.
        retype(cx, window, "0");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("port-field").label(),
                Some("0"),
                "the draft stays in the field"
            );
            assert!(
                window.find("port-error").visible(),
                "a zero port shows the range error"
            );
        })
        .unwrap();

        // A valid port clears the error and becomes the preferred port.
        retype(cx, window, "8080");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("port-error").is_none(),
                "a valid port clears the error"
            );
        })
        .unwrap();
        // The typed port persists through the control face and the observation
        // poll reports it back before any Start can read it (issue #102).
        wait_for_window(cx, window, |_, app| {
            shell.read(app).preferred_port() == 8080
        });
        assert_eq!(
            cx.read(|cx| shell.read(cx).preferred_port()),
            8080,
            "a valid port becomes the preferred port applied on the next Start"
        );
    }

    /// A backspace on an empty port draft is no change (issue #103): the
    /// keystroke transition reports that, so the caller neither persists nor
    /// repaints for a no-op, and the field's error is not rewritten.
    #[gpui_kit::test]
    fn a_backspace_on_an_empty_port_draft_changes_nothing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_adapters(cx, adapters(&[(1, "Ethernet", "192.168.1.5")]));

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_connection_loaded(cx, window);

        // Empty the draft with backspaces, one keystroke at a time: the five
        // characters are removed one by one, then a sixth lands on the empty
        // draft.
        let edits = cx.update(|cx| {
            shell.update(cx, |shell, _cx| {
                (0..6)
                    .map(|_| shell.connection.edit_port("backspace", None))
                    .collect::<Vec<_>>()
            })
        });
        assert_eq!(
            edits,
            vec![true, true, true, true, true, false],
            "a backspace edits only while the draft has a character to remove"
        );

        // The empty draft is invalid, so the error it already shows is not
        // rewritten by the no-op backspaces.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("port-field").label(),
                Some(""),
                "the draft stays empty"
            );
            assert!(
                window.find("port-error").visible(),
                "an empty draft shows the range error"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_connection_screen_renders_a_qr_of_the_shown_url_and_regenerates_it(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_adapters(
            cx,
            adapters(&[(1, "Ethernet", "192.168.1.5"), (5, "vEthernet", "10.0.0.2")]),
        );

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                .is_some_and(|label| label.starts_with("Ethernet ("))
        });

        // Stopped: the QR is unavailable beside "Not running", not drawn.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("connection-url").label(),
                Some("Not running"),
                "a stopped Host reads Not running"
            );
            assert!(
                window.try_find("connection-qr-code").is_none(),
                "the QR is hidden while stopped"
            );
            assert!(
                window.find("connection-qr-unavailable").visible(),
                "the card states the QR is unavailable while stopped"
            );
        })
        .unwrap();
        assert!(
            cx.read(|cx| shell.read(cx).rendered_qr().is_none()),
            "no QR encoding exists while stopped"
        );

        // Running: the drawn QR is a fresh encoding of exactly the shown URL.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });

        let shown_url = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                let qr = window.find("connection-qr-code");
                assert!(qr.visible(), "the QR is visible while running");
                let bounds = qr.bounds();
                assert!(
                    bounds.size.width >= px(200.) && bounds.size.height >= px(200.),
                    "the QR card holds a scannable square, got {bounds:?}"
                );
                assert!(
                    window.try_find("connection-qr-unavailable").is_none(),
                    "the unavailable note is gone while running"
                );
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();

        let rendered = cx
            .read(|cx| shell.read(cx).rendered_qr().cloned())
            .expect("the running Connection screen rendered a QR");
        assert_eq!(
            rendered,
            qr::QrEncoding::encode(&shown_url).expect("the shown URL encodes to a QR"),
            "the drawn QR is a fresh encoding of the shown URL"
        );
        assert_eq!(
            rendered.payload(),
            shown_url,
            "the QR payload is exactly the shown URL"
        );

        // Changing the adapter recomposes the URL, so the QR regenerates.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("adapter-picker", cx);
        })
        .unwrap();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("adapter-option-5", cx);
        })
        .unwrap();
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://10.0.0.2:"))
        });

        let new_url = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();
        let regenerated = cx
            .read(|cx| shell.read(cx).rendered_qr().cloned())
            .expect("the changed URL re-rendered a QR");
        assert_eq!(
            regenerated,
            qr::QrEncoding::encode(&new_url).expect("the changed URL encodes to a QR"),
            "the QR follows the changed adapter's URL"
        );
        assert_eq!(regenerated.payload(), new_url);
        assert_ne!(
            regenerated, rendered,
            "the QR changed when the composed URL changed"
        );

        // Stopping hides the QR again.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Stopped));
        // The observation loop drops the URL from the snapshot, so the QR
        // encoding is gone once the next round has run (issue #102).
        wait_for_window(cx, window, |_, app| shell.read(app).rendered_qr().is_none());
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(window.find("connection-url").label(), Some("Not running"));
            assert!(window.try_find("connection-qr-code").is_none());
            assert!(window.find("connection-qr-unavailable").visible());
        })
        .unwrap();
        assert!(cx.read(|cx| shell.read(cx).rendered_qr().is_none()));
    }

    /// The switchable test enumerator's modes (see
    /// [`a_failed_adapter_enumeration_keeps_the_observed_list_and_url`]).
    const ONE_ADAPTER: u8 = 0;
    const FAILING: u8 = 1;
    const TWO_ADAPTERS: u8 = 2;

    /// A failed adapter enumeration never blanks the Connection card
    /// (issue #102): the previously observed list, selection and URL stay,
    /// so the picker and the QR keep what the Host last reported — and the
    /// slow adapter cadence still picks up a later successful enumeration.
    #[gpui_kit::test]
    async fn a_failed_adapter_enumeration_keeps_the_observed_list_and_url(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();

        // A Host whose enumeration can be switched between succeeding and
        // failing: `if_addrs` can fail transiently, so the window must
        // survive that.
        let enumerator = Arc::new(std::sync::atomic::AtomicU8::new(ONE_ADAPTER));
        let switch = Arc::clone(&enumerator);
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let runtime = Arc::new(test_runtime());
        let host: SharedHost = Arc::new(Mutex::new(Host::with_app_data(
            runtime.handle().clone(),
            app_data.path(),
            move || match switch.load(Ordering::Relaxed) {
                FAILING => Err(std::io::Error::other("the enumeration failed")),
                TWO_ADAPTERS => Ok(adapters(&[
                    (1, "Ethernet", "192.168.1.5"),
                    (5, "vEthernet", "10.0.0.2"),
                ])),
                _ => Ok(adapters(&[(1, "Ethernet", "192.168.1.5")])),
            },
        )));
        let built = open_shell_window_for(cx, host, runtime, Some(app_data));
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = built;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_connection_loaded(cx, window);

        // Run the Host, so a URL is composed from the enumerated adapter.
        click_server_toggle(cx, window);
        wait_for_server_state(cx, &shell, |state| state.is_running());
        wait_for_window(cx, window, |window, _| {
            window
                .find("connection-url")
                .label()
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });
        let shown_url = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();

        // The next enumeration fails. Opening the adapter menu asks the next
        // observation round to re-read the adapter values at once.
        enumerator.store(FAILING, Ordering::Relaxed);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("adapter-picker", cx);
        })
        .unwrap();
        past_poll_rounds(cx, 2).await;

        // The failed round kept what was observed before it.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("adapter-picker").label(),
                Some("Ethernet (192.168.1.5)"),
                "a failed enumeration keeps the previously observed adapter"
            );
            assert!(
                window.try_find("adapter-option-5").is_none(),
                "the failed enumeration brought no adapters into the menu"
            );
            assert_eq!(
                window.find("connection-url").label(),
                Some(shown_url.as_str()),
                "a failed enumeration keeps the previously observed URL"
            );
            assert!(
                window.try_find("connection-qr-code").is_some(),
                "the QR survives a failed enumeration"
            );
        })
        .unwrap();
        assert!(
            cx.read(|cx| shell.read(cx).selected_adapter().is_some()),
            "a failed enumeration keeps the previously observed selection"
        );

        // A later successful enumeration arrives on the slow adapter cadence:
        // ten observation rounds later, the menu lists the second adapter
        // without any user action.
        enumerator.store(TWO_ADAPTERS, Ordering::Relaxed);
        past_poll_rounds(cx, ADAPTER_OBSERVATION_ROUNDS + 1).await;
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("adapter-option-5").label(),
                Some("vEthernet (10.0.0.2)"),
                "the slow cadence picks up a changed adapter list"
            );
        })
        .unwrap();
    }

    /// When the persisted preferred port is busy at Start, the URL shows the
    /// fallback port while the port field keeps the persisted preferred port,
    /// exactly as it will on the next launch (issue #45, #41).
    #[gpui_kit::test]
    fn a_busy_persisted_preferred_port_shows_the_fallback_in_the_url_but_keeps_the_field(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");

        // Hold a discovered port on every interface: the preferred port to
        // persist, kept busy through the Start.
        let occupied = std::net::TcpListener::bind("0.0.0.0:0")
            .expect("the dummy listener holds a free preferred port");
        let preferred = occupied
            .local_addr()
            .expect("the dummy listener reports its address")
            .port();

        {
            let runtime = test_runtime();
            let mut previous =
                Host::with_app_data(runtime.handle().clone(), app_data.path(), || {
                    Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
                });
            previous
                .set_preferred_port(Some(preferred))
                .expect("the preferred port should persist");
        }

        let shell_under_test = open_shell_window_with_app_data_and_adapters(
            cx,
            app_data.path(),
            adapters(&[(1, "Ethernet", "192.168.1.5")]),
        );
        cx.update_window(shell_under_test.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, shell_under_test.window, |window, _| {
            window
                .try_find("port-field")
                .and_then(|field| field.label().map(str::to_string))
                == Some(preferred.to_string())
        });

        cx.update_window(shell_under_test.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell_under_test.shell, |state| {
            matches!(state, ServerState::Running(_))
        });

        wait_for_window(cx, shell_under_test.window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });

        let (field_port, url_port) = cx
            .update_window(shell_under_test.window, |_, window, cx| {
                window.render_frame(cx);
                let field_port = window
                    .find("port-field")
                    .label()
                    .expect("the port is shown")
                    .to_string();
                let url_port = window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .trim_start_matches("http://192.168.1.5:")
                    .to_string();
                (field_port, url_port)
            })
            .unwrap();
        assert_eq!(
            field_port,
            preferred.to_string(),
            "the port field keeps the persisted preferred port"
        );
        assert_ne!(
            url_port, field_port,
            "the URL shows the fallback port, not the busy persisted preferred port"
        );

        drop(occupied);
    }

    /// A fresh launch loads the persisted preferred port and selected adapter
    /// from the settings store, re-resolving the adapter by its IPv4 identity
    /// rather than its position (issue #45).
    #[gpui_kit::test]
    fn a_launch_loads_the_persisted_port_and_adapter_from_the_settings_store(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let list = adapters(&[(1, "Ethernet", "192.168.1.5"), (5, "vEthernet", "10.0.0.2")]);

        // A previous launch stored a non-default port and the second adapter.
        {
            let runtime = test_runtime();
            let stored = list.clone();
            let mut previous =
                Host::with_app_data(runtime.handle().clone(), app_data.path(), move || {
                    Ok(stored.clone())
                });
            previous
                .set_preferred_port(Some(8080))
                .expect("the preferred port should persist");
            previous
                .set_selected_adapter(Some(std::net::Ipv4Addr::new(10, 0, 0, 2)))
                .expect("the selected adapter should persist");
        }

        let shell_under_test =
            open_shell_window_with_app_data_and_adapters(cx, app_data.path(), list);

        cx.update_window(shell_under_test.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, shell_under_test.window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("vEthernet (10.0.0.2)".to_string())
        });

        cx.update_window(shell_under_test.window, |_, window, cx| {
            window.render_frame(cx);

            assert_eq!(
                window.find("port-field").label(),
                Some("8080"),
                "the port field opens with the persisted preferred port"
            );
            assert_eq!(
                window.find("adapter-picker").label(),
                Some("vEthernet (10.0.0.2)"),
                "the adapter picker re-selects the persisted adapter"
            );
        })
        .unwrap();

        assert_eq!(
            cx.read(|cx| shell_under_test.shell.read(cx).preferred_port()),
            8080,
            "the entity applies the persisted preferred port"
        );
        assert_eq!(
            cx.read(|cx| shell_under_test
                .shell
                .read(cx)
                .selected_adapter()
                .map(|adapter| adapter.ipv4)),
            Some(std::net::Ipv4Addr::new(10, 0, 0, 2)),
            "the entity selects the persisted adapter"
        );
    }

    /// A persisted adapter that no longer exists never breaks the screen: the
    /// selection falls back to the private-LAN default (issue #45, #42).
    #[gpui_kit::test]
    fn a_missing_persisted_adapter_falls_back_to_the_private_lan_default(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");

        // A previous launch stored an adapter that has since disappeared.
        {
            let runtime = test_runtime();
            let mut previous =
                Host::with_app_data(runtime.handle().clone(), app_data.path(), || {
                    Ok(adapters(&[(1, "Ethernet", "192.168.1.5")]))
                });
            previous
                .set_selected_adapter(Some(std::net::Ipv4Addr::new(192, 168, 1, 99)))
                .expect("the selected adapter should persist");
        }

        let shell_under_test = open_shell_window_with_app_data_and_adapters(
            cx,
            app_data.path(),
            adapters(&[(1, "Ethernet", "192.168.1.5"), (5, "vEthernet", "10.0.0.2")]),
        );

        cx.update_window(shell_under_test.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, shell_under_test.window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("Ethernet (192.168.1.5)".to_string())
        });

        cx.update_window(shell_under_test.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("adapter-picker").label(),
                Some("Ethernet (192.168.1.5)"),
                "a gone persisted adapter falls back to the private-LAN default"
            );
        })
        .unwrap();

        assert_eq!(
            cx.read(|cx| shell_under_test
                .shell
                .read(cx)
                .selected_adapter()
                .map(|adapter| adapter.ipv4)),
            Some(std::net::Ipv4Addr::new(192, 168, 1, 5)),
            "the entity selects the private-LAN default"
        );
    }

    /// Choosing a port and an adapter and starting persists both; a relaunch
    /// over the same store shows them again, and deleting the store restores
    /// the defaults (issue #45).
    #[gpui_kit::test]
    fn choosing_a_port_and_adapter_persists_across_launches_and_deleting_the_store_restores_defaults(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let list = adapters(&[(1, "Ethernet", "192.168.1.5"), (5, "vEthernet", "10.0.0.2")]);

        // First launch: choose port 8080 and the second adapter, then Start.
        let first = open_shell_window_with_app_data_and_adapters(cx, app_data.path(), list.clone());
        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, first.window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("Ethernet (192.168.1.5)".to_string())
        });

        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("port-field", cx);
            for _ in 0..5 {
                window.press("backspace", cx);
            }
            window.input("8080", cx);
        })
        .unwrap();

        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("adapter-picker", cx);
        })
        .unwrap();
        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("adapter-option-5", cx);
        })
        .unwrap();
        wait_for_window(cx, first.window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("vEthernet (10.0.0.2)".to_string())
        });

        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &first.shell, |state| {
            matches!(state, ServerState::Running(_))
        });

        // Both values reached the store.
        {
            let runtime = test_runtime();
            let stored = list.clone();
            let reloaded =
                Host::with_app_data(runtime.handle().clone(), app_data.path(), move || {
                    Ok(stored.clone())
                });
            assert_eq!(
                reloaded.preferred_port(),
                Some(8080),
                "Start persists the chosen preferred port"
            );
            assert_eq!(
                reloaded.selected_adapter(),
                Some(std::net::Ipv4Addr::new(10, 0, 0, 2)),
                "choosing an adapter persists its IPv4 identity"
            );
        }

        // Stop the first launch so its port is released before the relaunch.
        cx.update_window(first.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &first.shell, |state| {
            matches!(state, ServerState::Stopped)
        });

        // Relaunch over the same store: the screen opens with both values.
        let second =
            open_shell_window_with_app_data_and_adapters(cx, app_data.path(), list.clone());
        cx.update_window(second.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, second.window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("vEthernet (10.0.0.2)".to_string())
        });
        cx.update_window(second.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("port-field").label(),
                Some("8080"),
                "the relaunch shows the persisted preferred port"
            );
            assert_eq!(
                window.find("adapter-picker").label(),
                Some("vEthernet (10.0.0.2)"),
                "the relaunch shows the persisted adapter selected"
            );
        })
        .unwrap();

        // Deleting the store restores the defaults on the next launch.
        std::fs::remove_file(app_data.path().join("settings.json"))
            .expect("the settings file to dissolve");

        let third = open_shell_window_with_app_data_and_adapters(cx, app_data.path(), list);
        cx.update_window(third.window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_window(cx, third.window, |window, _| {
            window
                .try_find("adapter-picker")
                .and_then(|picker| picker.label().map(str::to_string))
                == Some("Ethernet (192.168.1.5)".to_string())
        });
        cx.update_window(third.window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("port-field").label(),
                Some("45152"),
                "deleting the store restores the default preferred port"
            );
            assert_eq!(
                window.find("adapter-picker").label(),
                Some("Ethernet (192.168.1.5)"),
                "deleting the store restores the private-LAN default adapter"
            );
        })
        .unwrap();
    }

    /// The Connection screen's QR payload: the address plus the control face's
    /// current Pairing Token when a password is set, and the address alone when
    /// no password is set (issue #61). Regenerate swaps the token, so the drawn
    /// QR re-renders with the new value and the old one dies host-side.
    #[gpui_kit::test]
    fn a_password_set_qr_carries_the_pairing_token_and_regenerate_swaps_it(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let app_data = TempDir::new().expect("the temporary app-data folder should exist");
        let (shell_under_test, host) = open_shell_window_with_password_store(cx, app_data.path());
        let TestShell {
            window,
            shell,
            runtime,
            ..
        } = shell_under_test;

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_connection_loaded(cx, window);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });

        // No password yet: the QR is the bare URL, and the token controls are
        // absent (acceptance: "With no password set ... no Regenerate control
        // or expiry note shown").
        let bare_url = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();
        let bare = cx
            .read(|cx| shell.read(cx).rendered_qr().cloned())
            .expect("the running Connection screen rendered a QR");
        assert_eq!(
            bare.payload(),
            bare_url,
            "without a password the QR stays the bare URL"
        );
        assert!(
            !bare.payload().contains("pair_token="),
            "no token is appended without a password"
        );
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("qr-regenerate").is_none(),
                "no Regenerate control without a password"
            );
            assert!(
                window.try_find("qr-expiry-note").is_none(),
                "no single-use expiry note without a password"
            );
        })
        .unwrap();

        // Setting a password mints the Pairing Token the QR must carry.
        set_password_through_the_card(cx, window);
        let first = runtime_pairing_token(&runtime, &host);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
        })
        .unwrap();
        let shown_url = cx
            .update_window(window, |_, window, _| {
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();
        let password_payload = cx
            .read(|cx| shell.read(cx).rendered_qr().cloned())
            .expect("the QR is drawn");
        assert_eq!(
            password_payload.payload(),
            format!("{shown_url}?pair_token={}", first.token),
            "the QR encodes the address plus the control face's current token"
        );
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.find("qr-regenerate").visible(),
                "a password shows the Regenerate control"
            );
            assert_eq!(
                window.find("qr-expiry-note").label(),
                Some(QR_EXPIRY_NOTE),
                "a password shows the single-use expiry note"
            );
        })
        .unwrap();

        let old_payload = password_payload.payload().to_string();

        // Regenerate: the control face mints a new token, invalidating the old
        // one, and the QR re-renders with it.
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("qr-regenerate", cx);
        })
        .unwrap();
        let probe = shell.clone();
        let waiting_for = old_payload.clone();
        wait_for_window(cx, window, move |window, cx| {
            window.render_frame(cx);
            probe
                .read(cx)
                .rendered_qr()
                .map(|qr| qr.payload().to_string())
                != Some(waiting_for.clone())
        });

        let second = runtime_pairing_token(&runtime, &host);
        assert_ne!(
            first.token, second.token,
            "Regenerate replaces the Pairing Token"
        );
        let regenerated = cx
            .read(|cx| shell.read(cx).rendered_qr().cloned())
            .expect("Regenerate re-rendered the QR");
        assert_eq!(
            regenerated.payload(),
            format!("{shown_url}?pair_token={}", second.token),
            "the QR carries the newly regenerated token"
        );
        assert_ne!(
            regenerated.payload(),
            old_payload,
            "the old token is no longer in the QR"
        );
    }

    /// Without a password the QR stays the bare URL and the token-only controls
    /// (Regenerate and the single-use expiry note) are not shown (issue #61).
    #[gpui_kit::test]
    fn without_a_password_the_qr_stays_bare_and_shows_no_token_controls(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        cx.executor().allow_parking();
        let TestShell {
            window,
            shell,
            runtime: _runtime,
            _app_data,
        } = open_shell_window_with_adapters(cx, adapters(&[(1, "Ethernet", "192.168.1.5")]));

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("nav-connection", cx);
        })
        .unwrap();
        wait_for_connection_loaded(cx, window);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.click("server-toggle", cx);
        })
        .unwrap();
        wait_for_server_state(cx, &shell, |state| matches!(state, ServerState::Running(_)));
        wait_for_window(cx, window, |window, _| {
            window
                .try_find("connection-url")
                .and_then(|url| url.label().map(str::to_string))
                .is_some_and(|url| url.starts_with("http://192.168.1.5:"))
        });

        let shown_url = cx
            .update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window
                    .find("connection-url")
                    .label()
                    .expect("the address is shown")
                    .to_string()
            })
            .unwrap();
        let rendered = cx
            .read(|cx| shell.read(cx).rendered_qr().cloned())
            .expect("the running Connection screen rendered a QR");
        assert_eq!(
            rendered.payload(),
            shown_url,
            "without a password the QR is the bare URL"
        );
        assert!(
            !rendered.payload().contains("pair_token="),
            "without a password no token is appended"
        );

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert!(
                window.try_find("qr-regenerate").is_none(),
                "no Regenerate control without a password"
            );
            assert!(
                window.try_find("qr-expiry-note").is_none(),
                "no single-use expiry note without a password"
            );
        })
        .unwrap();
    }
}
