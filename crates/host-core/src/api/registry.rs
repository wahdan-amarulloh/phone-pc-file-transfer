//! The in-memory registry shared by the network and control faces under a lock
//! (issue #77): the Approval toggle, the Device records and the Sessions.
//!
//! Device records live for the Host run only; the spec persists known
//! *Companion App* Devices, not Web Client ones. Web Client Sessions end when
//! the Host stops, so a cookie from before a Stop is unknown after the next
//! Start. The Approval toggle is in-memory only here; persisting it is a
//! follow-up on the settings store (#50).

use std::sync::MutexGuard;

use serde::Serialize;

/// A Device known to the Host for this run.
///
/// `kind` is `"web"` or `"companion"`. The `remote_addr` is kept to derive the
/// display name and is not serialized — the contract's Device object carries
/// only `device_id`, `display_name` and `kind` (docs/host-api.md §4).
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Device {
    pub(crate) device_id: String,
    pub(crate) display_name: String,
    pub(crate) kind: &'static str,
    /// Retained for the Devices screen (#49); the display name already carries
    /// the remote address, so nothing reads the raw field yet.
    #[allow(dead_code)]
    #[serde(skip)]
    pub(crate) remote_addr: String,
}

/// A live Session: one per Device, keyed by the opaque 256-bit cookie token.
pub(crate) struct Session {
    pub(crate) session_id: String,
    pub(crate) device_id: String,
    pub(crate) kind: &'static str,
}

/// The registry behind [`super::SharedRegistry`].
pub(crate) struct Registry {
    approval_required: bool,
    devices: std::collections::HashMap<String, Device>,
    sessions: std::collections::HashMap<String, Session>,
}

impl Registry {
    /// Creates a registry with Approval on by default (docs/host-api.md §3).
    pub(crate) fn new() -> Self {
        Self {
            approval_required: true,
            devices: std::collections::HashMap::new(),
            sessions: std::collections::HashMap::new(),
        }
    }

    /// Whether a new Device needs Approval when no password is set.
    pub(crate) fn approval_required(&self) -> bool {
        self.approval_required
    }

    /// Sets the Approval toggle. In-memory only; persisting it is a follow-up.
    pub(crate) fn set_approval_required(&mut self, required: bool) {
        self.approval_required = required;
    }

    /// The live Session for `token`, if any.
    pub(crate) fn session(&self, token: &str) -> Option<&Session> {
        self.sessions.get(token)
    }

    /// The Device record for `device_id`, if any.
    pub(crate) fn device(&self, device_id: &str) -> Option<&Device> {
        self.devices.get(device_id)
    }

    /// Admits a Device immediately (Approval off) and mints its Session.
    ///
    /// Stores the Device keyed by `device_id` and the Session keyed by the
    /// opaque cookie `token`. There is one Session per Device at a time; this
    /// slice does not reuse Device identity (that is #79).
    pub(crate) fn admit(&mut self, device: Device, token: String, session: Session) {
        self.devices.insert(device.device_id.clone(), device);
        self.sessions.insert(token, session);
    }

    /// Ends the Session for `token` and drops its Device record. Returns
    /// whether a Session was live for that token.
    pub(crate) fn end_session(&mut self, token: &str) -> bool {
        match self.sessions.remove(token) {
            Some(session) => {
                self.devices.remove(&session.device_id);
                true
            }
            None => false,
        }
    }

    /// Ends every Session and drops every Device record. Called on `stop`, so a
    /// cookie from before a Stop is unknown after the next Start.
    pub(crate) fn clear_run(&mut self) {
        self.devices.clear();
        self.sessions.clear();
    }
}

/// Locks the shared registry, treating a poisoned lock as the last value so a
/// panicking handler never wedges the Host.
pub(crate) fn lock(state: &super::SharedRegistry) -> MutexGuard<'_, Registry> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
