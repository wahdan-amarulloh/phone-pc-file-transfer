//! The Host window: the GPUI shell around the UI-free Host core.
//!
//! `host-core` stays free of any window toolkit (ADR 0003). This crate owns the
//! window, the GPUI executor and the Host's own tokio runtime; the Host starts
//! stopped, and closing the window stops it and quits the process (ADR 0005).
//!
//! The shell follows `docs/design/README.md` and the colors in
//! `docs/design/tokens.json`: a 40 px title bar across the top, a 264 px left
//! sidebar, and the main area beside it. The sidebar carries the server block
//! (status pill, URL, Start/Stop button, security summary with the Approval
//! Toggle), the nav list and the plain-HTTP notice pinned at the bottom.
//! Explorer is the default screen; the Connection nav item switches the main
//! area to the Connection screen (adapter picker, port field and address
//! field), the Devices nav item to the Devices screen (the connected Devices
//! with Rename/Revoke and the waiting Pairing requests with Deny/Approve,
//! #49) and the Settings nav item to the Settings screen (Shared Folders,
//! Receive Folder, Transfer limit).
//!
//! The shell observes the Host's control face from the background runtime —
//! one poll, one snapshot, one notification path (issues #84, #102): the
//! Approval state, the pending Pairing requests, the connected Devices, the
//! Shared Folders, the Receive Folder, the Transfer limit, the password state
//! and the Pairing Token all come from that snapshot.

pub(crate) mod approval_dialog;
pub mod colors;
pub mod folder_picker;
pub mod qr;
pub(crate) mod screens;
pub(crate) mod shell;
pub(crate) mod snapshot;
pub(crate) mod transfer_text;
pub mod widgets;

pub use shell::run;

pub(crate) use shell::{SharedHost, Shell, MONO_FONT};
// The test seams the screens' and the harness's own test modules reach through
// the crate root (`crate::ServerState`, `crate::WINDOW_WIDTH`, …).
#[cfg(test)]
pub(crate) use shell::{
    ServerState, SECURITY_SUMMARY_OFF, SECURITY_SUMMARY_ON, WINDOW_HEIGHT, WINDOW_WIDTH,
};
pub(crate) use snapshot::ObservedState;
#[cfg(test)]
pub(crate) use snapshot::{ObservedTransfer, ADAPTER_OBSERVATION_ROUNDS, OBSERVATION_INTERVAL};

// The crate-root names the test harness reaches through `use super::*`
// (`test_support.rs`), kept here so no sibling file needs an edit.
#[cfg(test)]
mod test_support;
#[cfg(test)]
use gpui_kit::{px, size, App, AppContext as _, Context, Entity, Window};
#[cfg(test)]
use host_core::Host;
use host_core::NetworkAdapter;
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use tokio::sync::Mutex;
