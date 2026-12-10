//! The in-memory registry shared by the network and control faces under a lock
//! (issue #77): the Approval toggle, the Device records, the Sessions and the
//! held Pairing requests (issue #78).
//!
//! Device records live for the Host run only; the spec persists known
//! *Companion App* Devices, not Web Client ones. Web Client Sessions end when
//! the Host stops, so a cookie from before a Stop is unknown after the next
//! Start. The Approval toggle and the Pairing expiry are in-memory only here;
//! persisting them is a follow-up on the settings store (#50).
//!
//! Expiry is evaluated lazily (issue #78): a pending request whose
//! `asked_ms + expiry` has passed reads as `expired` on the poll and on the
//! pending list, and is not offered for approval; no background timer runs.

use std::sync::MutexGuard;

use serde::Serialize;

use crate::{ConnectedDevice, DeviceActionError, PairingActionError, PendingPairingRequest};

/// A Device known to the Host for this run.
///
/// `kind` is `"web"` or `"companion"`. A Web Client Device is identified for
/// re-pairing by its browser family plus remote IP (issue #79); `browser` and
/// `remote_addr` are not serialized — the contract's Device object carries
/// only `device_id`, `display_name` and `kind` (docs/host-api.md §4).
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Device {
    pub(crate) device_id: String,
    pub(crate) display_name: String,
    pub(crate) kind: &'static str,
    /// The browser family, so a later pair from the same browser and remote IP
    /// reuses this record (re-pair identity, issue #79).
    #[serde(skip)]
    pub(crate) browser: String,
    /// The remote IP address, the identity's second half and the address the
    /// connected-Devices list reports.
    #[serde(skip)]
    pub(crate) remote_addr: String,
}

/// A live Session: one per Device, keyed by the opaque 256-bit cookie token.
#[derive(Clone)]
pub(crate) struct Session {
    pub(crate) session_id: String,
    pub(crate) device_id: String,
    pub(crate) kind: &'static str,
}

/// The state of a held Pairing request (issue #78).
///
/// `pending` is the only mutable-from state: it moves to `approved` (the
/// control face approved, creating the Device and its Session), `denied` (the
/// control face denied) or `expired` (lazily, once `asked_ms + expiry` has
/// passed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PairingState {
    Pending,
    Approved,
    Denied,
    Expired,
}

/// A Pairing request held while Approval is on (issue #78).
///
/// The `pairing_request_id` is the poll secret, so the poll route needs no
/// Session. On approval the request carries the created Device and the opaque
/// cookie token of its Session; the first approved poll sets the cookie and
/// flips `cookie_delivered`, so a second poll returns the same status without
/// re-minting one.
pub(crate) struct PairingRequest {
    pub(crate) pairing_request_id: String,
    /// The browser family, for the Host user to judge the request.
    pub(crate) browser: String,
    /// The remote socket address the request came from.
    pub(crate) remote_addr: String,
    /// The remote IP, the re-pair identity's address half (issue #79).
    pub(crate) remote_ip: String,
    /// The display name derived for the Device-to-be.
    pub(crate) display_name: String,
    /// `"web"` or `"companion"`, carried to the Device creation on approval.
    pub(crate) kind: &'static str,
    /// When the request was held, in milliseconds since the Unix epoch.
    pub(crate) asked_ms: u64,
    pub(crate) state: PairingState,
    /// The Device created on approval.
    pub(crate) device: Option<Device>,
    /// The opaque cookie token of the Session created on approval.
    pub(crate) session_token: Option<String>,
    /// Whether the approved poll already set the cookie (single mint, §4.3).
    pub(crate) cookie_delivered: bool,
}

/// The registry behind [`super::SharedRegistry`].
pub(crate) struct Registry {
    approval_required: bool,
    /// The Host's optional password, stored only as an argon2id hash (issue
    /// #56). `None` means no password is set and Approval governs new Devices.
    /// This is the network face's live copy, seeded from the settings store at
    /// construction and updated by `set_password`/`clear_password`.
    password_hash: Option<String>,
    devices: std::collections::HashMap<String, Device>,
    sessions: std::collections::HashMap<String, Session>,
    /// Held Pairing requests in arrival order (issue #78).
    pairing_requests: Vec<PairingRequest>,
    /// How long a pending Pairing request stays valid, in milliseconds.
    /// Default 5 minutes (docs/host-api.md §3); configurable so a seam-1 test
    /// uses a short expiry and observes `expired`.
    pairing_expiry_ms: u64,
}

impl Registry {
    /// Creates a registry with Approval on by default (docs/host-api.md §3)
    /// and the 5-minute pending-Pairing expiry.
    pub(crate) fn new() -> Self {
        Self {
            approval_required: true,
            password_hash: None,
            devices: std::collections::HashMap::new(),
            sessions: std::collections::HashMap::new(),
            pairing_requests: Vec::new(),
            pairing_expiry_ms: PAIRING_EXPIRY_MS,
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

    /// The stored password hash, if a password is set (issue #56). Cloned so a
    /// caller can verify it after releasing the registry lock.
    pub(crate) fn password_hash(&self) -> Option<String> {
        self.password_hash.clone()
    }

    /// Sets the stored password hash (issue #56): `Some` gates new joins behind
    /// it; `None` returns the Host to Approval-governed joins.
    pub(crate) fn set_password_hash(&mut self, hash: Option<String>) {
        self.password_hash = hash;
    }

    /// Sets the pending-Pairing expiry in milliseconds (issue #78). The Host
    /// window and tests alike use this; the default stays at 5 minutes.
    pub(crate) fn set_pairing_expiry_ms(&mut self, ms: u64) {
        self.pairing_expiry_ms = ms;
    }

    /// The live Session for `token`, if any.
    pub(crate) fn session(&self, token: &str) -> Option<&Session> {
        self.sessions.get(token)
    }

    /// The Device record for `device_id`, if any.
    pub(crate) fn device(&self, device_id: &str) -> Option<&Device> {
        self.devices.get(device_id)
    }

    /// Admits a Device and mints its Session (issue #79's re-pair identity).
    ///
    /// A Web Client pair from the same browser family and remote IP as an
    /// existing Device reuses that record — keeping its `device_id` and any
    /// renamed `display_name` — and replaces its live Session, so the old
    /// cookie becomes unknown (end reason `replaced`; the feed is #54). A
    /// distinct family or address, or a Companion App client, mints a new
    /// Device. Returns the Device, the new Session, and its cookie token.
    pub(crate) fn admit_or_repair(
        &mut self,
        browser: String,
        remote_ip: String,
        display_name: String,
        kind: &'static str,
    ) -> (Device, Session, String) {
        let existing = if kind == "web" {
            self.devices
                .values()
                .find(|device| {
                    device.kind == "web"
                        && device.browser == browser
                        && device.remote_addr == remote_ip
                })
                .cloned()
        } else {
            None
        };

        let device = match existing {
            Some(existing) => {
                // One Session per Device: the old token becomes unknown.
                self.sessions
                    .retain(|_, session| session.device_id != existing.device_id);
                existing
            }
            None => {
                let device = Device {
                    device_id: super::mint_id("dev_", 6),
                    display_name,
                    kind,
                    browser,
                    remote_addr: remote_ip,
                };
                self.devices
                    .insert(device.device_id.clone(), device.clone());
                device
            }
        };

        let session = Session {
            session_id: super::mint_id("ses_", 8),
            device_id: device.device_id.clone(),
            kind,
        };
        let token = super::mint_id("", 32);
        self.sessions.insert(token.clone(), session.clone());
        (device, session, token)
    }

    /// The connected Devices (issue #79): those with a live Session, sorted by
    /// `device_id` for a stable order, each with its display name, kind and
    /// remote address.
    pub(crate) fn connected_devices(&self) -> Vec<ConnectedDevice> {
        let mut connected: Vec<ConnectedDevice> = self
            .sessions
            .values()
            .filter_map(|session| {
                self.devices
                    .get(&session.device_id)
                    .map(|device| ConnectedDevice {
                        device_id: device.device_id.clone(),
                        display_name: device.display_name.clone(),
                        kind: device.kind.to_string(),
                        remote_addr: device.remote_addr.clone(),
                    })
            })
            .collect();
        connected.sort_by(|a, b| a.device_id.cmp(&b.device_id));
        connected
    }

    /// Renames a Device by id (issue #79): the new `display_name` is kept, so
    /// a later Session for the same browser family and remote address reports
    /// the new name. An unknown id is an error, never a panic.
    pub(crate) fn rename_device(
        &mut self,
        device_id: &str,
        display_name: &str,
    ) -> Result<(), DeviceActionError> {
        let device = self
            .devices
            .get_mut(device_id)
            .ok_or(DeviceActionError::NotFound)?;
        device.display_name = display_name.to_string();
        Ok(())
    }

    /// Revokes a Device by id (issue #79): ends its Session and drops its
    /// Device record, so the Device leaves the connected list, its cookie is
    /// unknown, and the same browser family and address may pair again as a
    /// fresh Device. An unknown or already-revoked id is an error, never a
    /// panic.
    pub(crate) fn revoke_device(&mut self, device_id: &str) -> Result<(), DeviceActionError> {
        if !self.devices.contains_key(device_id) {
            return Err(DeviceActionError::NotFound);
        }
        self.sessions
            .retain(|_, session| session.device_id != device_id);
        self.devices.remove(device_id);
        Ok(())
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

    /// Ends every Session and drops every Device record and every Pairing
    /// request. Called on `stop`, so a cookie from before a Stop is unknown
    /// after the next Start.
    pub(crate) fn clear_run(&mut self) {
        self.devices.clear();
        self.sessions.clear();
        self.pairing_requests.clear();
    }

    /// Stores a held Pairing request (issue #78). It becomes pending and is
    /// offered for approval until the expiry passes.
    pub(crate) fn add_pairing_request(&mut self, request: PairingRequest) {
        self.pairing_requests.push(request);
    }

    /// The held Pairing request for `pairing_request_id`, if any, with any
    /// lazy expiry applied first.
    pub(crate) fn pairing_request(
        &mut self,
        pairing_request_id: &str,
        now_ms: u64,
    ) -> Option<&PairingRequest> {
        self.expire_pairing_request(pairing_request_id, now_ms);
        self.pairing_requests
            .iter()
            .find(|request| request.pairing_request_id == pairing_request_id)
    }

    /// Marks the approved poll's cookie as delivered, so a second poll does
    /// not re-mint one (docs/host-api.md §4.3).
    pub(crate) fn mark_cookie_delivered(&mut self, pairing_request_id: &str) {
        if let Some(request) = self
            .pairing_requests
            .iter_mut()
            .find(|request| request.pairing_request_id == pairing_request_id)
        {
            request.cookie_delivered = true;
        }
    }

    /// The pending Pairing requests in arrival order (issue #78), with any
    /// lazily expired requests left out: they are not offered for approval.
    pub(crate) fn pending_pairing_requests(&self, now_ms: u64) -> Vec<PendingPairingRequest> {
        self.pairing_requests
            .iter()
            .filter(|request| {
                request.state == PairingState::Pending
                    && now_ms < request.asked_ms.saturating_add(self.pairing_expiry_ms)
            })
            .map(|request| PendingPairingRequest {
                pairing_request_id: request.pairing_request_id.clone(),
                browser: request.browser.clone(),
                remote_addr: request.remote_addr.clone(),
                display_name: request.display_name.clone(),
                asked_ms: request.asked_ms,
            })
            .collect()
    }

    /// Approves a pending Pairing request (issue #78): creates the Device and
    /// its Session, and moves the request to `approved`, so the next poll sets
    /// the cookie. An already-known Web Client Device is reused and its Session
    /// replaced (issue #79's re-pair identity). An unknown or already-resolved
    /// id is an error, never a panic.
    pub(crate) fn approve_pairing_request(
        &mut self,
        pairing_request_id: &str,
        now_ms: u64,
    ) -> Result<(), PairingActionError> {
        self.expire_pairing_request(pairing_request_id, now_ms);
        let index = self
            .pairing_requests
            .iter()
            .position(|request| request.pairing_request_id == pairing_request_id)
            .ok_or(PairingActionError::NotFound)?;
        if self.pairing_requests[index].state != PairingState::Pending {
            return Err(PairingActionError::AlreadyResolved);
        }

        let browser = self.pairing_requests[index].browser.clone();
        let remote_ip = self.pairing_requests[index].remote_ip.clone();
        let display_name = self.pairing_requests[index].display_name.clone();
        let kind = self.pairing_requests[index].kind;
        let (device, _session, token) =
            self.admit_or_repair(browser, remote_ip, display_name, kind);

        let request = &mut self.pairing_requests[index];
        request.state = PairingState::Approved;
        request.device = Some(device);
        request.session_token = Some(token);
        request.cookie_delivered = false;
        Ok(())
    }

    /// Denies a pending Pairing request (issue #78): the client's poll
    /// returns `denied` and no cookie is ever set. An unknown or
    /// already-resolved id is an error, never a panic.
    pub(crate) fn deny_pairing_request(
        &mut self,
        pairing_request_id: &str,
        now_ms: u64,
    ) -> Result<(), PairingActionError> {
        self.expire_pairing_request(pairing_request_id, now_ms);
        let request = self
            .pairing_requests
            .iter_mut()
            .find(|request| request.pairing_request_id == pairing_request_id)
            .ok_or(PairingActionError::NotFound)?;
        if request.state != PairingState::Pending {
            return Err(PairingActionError::AlreadyResolved);
        }
        request.state = PairingState::Denied;
        Ok(())
    }

    /// Applies lazy expiry (issue #78): a request still pending whose
    /// `asked_ms + expiry` has passed moves to `expired`, so no background
    /// timer is needed.
    fn expire_pairing_request(&mut self, pairing_request_id: &str, now_ms: u64) {
        if let Some(request) = self
            .pairing_requests
            .iter_mut()
            .find(|request| request.pairing_request_id == pairing_request_id)
        {
            if request.state == PairingState::Pending
                && now_ms >= request.asked_ms.saturating_add(self.pairing_expiry_ms)
            {
                request.state = PairingState::Expired;
            }
        }
    }
}

/// The default pending-Pairing expiry: 5 minutes (docs/host-api.md §3).
const PAIRING_EXPIRY_MS: u64 = 5 * 60 * 1000;

/// Locks the shared registry, treating a poisoned lock as the last value so a
/// panicking handler never wedges the Host.
pub(crate) fn lock(state: &super::SharedRegistry) -> MutexGuard<'_, Registry> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
