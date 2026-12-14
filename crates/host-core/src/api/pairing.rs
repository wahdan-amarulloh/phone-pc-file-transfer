//! The held Pairing requests and the Pairing Token (issue #98): the state the
//! network face and the control face share for Pairing, behind one module.
//!
//! One operation owns each concern. Every entry point first sweeps the held
//! requests, so the pending list and the poll apply one expiry comparison and
//! cannot disagree whatever order they are called in. The Pairing Token's
//! expiry is decided by one shared comparison too ([`Pairing::token_is_live`]);
//! nothing sweeps the token — an expired token is simply never returned or
//! spent. `poll` answers a typed [`PollOutcome`] instead of a state a caller
//! must interpret.
//!
//! The module owns no Device, Session or store: [`Pairing::approve`] writes
//! into the maps and store it is handed, so those stay where they are.

use std::collections::HashMap;

use super::mint_id;
use super::registry::{self, ClientKind, Device, Session};
use crate::companion_devices::CompanionDeviceStore;
use crate::{PairingActionError, PendingPairingRequest};

/// The default pending-Pairing expiry: 5 minutes (docs/host-api.md §3).
const PAIRING_EXPIRY_MS: u64 = 5 * 60 * 1000;

/// The default Pairing Token validity: 2 minutes (docs/host-api.md §3).
const PAIRING_TOKEN_EXPIRY_MS: u64 = 2 * 60 * 1000;

/// What the network face hands [`Pairing::hold`] to store a new request: the
/// facts the Host user judges it by, plus the identity its approval admits.
pub(crate) struct NewRequest {
    pub(crate) browser: String,
    pub(crate) remote_addr: String,
    pub(crate) remote_ip: String,
    pub(crate) display_name: String,
    pub(crate) kind: ClientKind,
    pub(crate) identity: String,
}

/// An approved request as the poll reports it: the Device created at approval,
/// the Session cookie token to mint, the identity the token check uses, and
/// whether the cookie or the Device Token has already been delivered.
pub(crate) struct Approved {
    pub(crate) device: Device,
    pub(crate) session_token: String,
    pub(crate) identity: String,
    pub(crate) cookie_pending: bool,
    pub(crate) device_token_pending: bool,
}

/// The answer to [`Pairing::poll`] (docs/host-api.md §4.3): pending, approved,
/// denied or expired, and an unknown id as unknown (the route answers 404).
pub(crate) enum PollOutcome {
    Pending,
    Approved(Approved),
    Denied,
    Expired,
    Unknown,
}

/// The state of a held Pairing request (issue #78).
///
/// `pending` is the only mutable-from state: it moves to `approved` (the
/// control face approved, creating the Device and its Session), `denied` (the
/// control face denied) or `expired` (in [`Pairing::sweep`], at the entry of
/// the next operation once `asked_ms + expiry` has passed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PairingState {
    Pending,
    Approved,
    Denied,
    Expired,
}

/// A Pairing request held while Approval is on (issue #78).
struct PairingRequest {
    pairing_request_id: String,
    browser: String,
    remote_addr: String,
    remote_ip: String,
    display_name: String,
    kind: ClientKind,
    identity: String,
    asked_ms: u64,
    state: PairingState,
    device: Option<Device>,
    session_token: Option<String>,
    cookie_delivered: bool,
    token_delivered: bool,
}

/// The Pairing requests and the Pairing Token, owned by one module (issue #98).
pub(crate) struct Pairing {
    requests: Vec<PairingRequest>,
    expiry_ms: u64,
    token: Option<(String, u64)>,
    token_expiry_ms: u64,
}

impl Pairing {
    pub(crate) fn new() -> Self {
        Self {
            requests: Vec::new(),
            expiry_ms: PAIRING_EXPIRY_MS,
            token: None,
            token_expiry_ms: PAIRING_TOKEN_EXPIRY_MS,
        }
    }

    /// Holds a new Pairing request (issue #78): sweeps first, appends it as
    /// pending, and returns the id the poll secret uses.
    pub(crate) fn hold(&mut self, request: NewRequest, now_ms: u64) -> String {
        self.sweep(now_ms);
        let pairing_request_id = mint_id("pair_", 8);
        self.requests.push(PairingRequest {
            pairing_request_id: pairing_request_id.clone(),
            browser: request.browser,
            remote_addr: request.remote_addr,
            remote_ip: request.remote_ip,
            display_name: request.display_name,
            kind: request.kind,
            identity: request.identity,
            asked_ms: now_ms,
            state: PairingState::Pending,
            device: None,
            session_token: None,
            cookie_delivered: false,
            token_delivered: false,
        });
        pairing_request_id
    }

    /// The answer to a poll (docs/host-api.md §4.3, issue #78): sweeps first, so
    /// it agrees with [`Pairing::pending`] on whether a request has expired.
    pub(crate) fn poll(&mut self, id: &str, now_ms: u64) -> PollOutcome {
        self.sweep(now_ms);
        let Some(request) = self
            .requests
            .iter()
            .find(|request| request.pairing_request_id == id)
        else {
            return PollOutcome::Unknown;
        };
        match request.state {
            PairingState::Pending => PollOutcome::Pending,
            PairingState::Denied => PollOutcome::Denied,
            PairingState::Expired => PollOutcome::Expired,
            PairingState::Approved => {
                let device = request
                    .device
                    .clone()
                    .expect("an approved request carries its Device");
                let session_token = request
                    .session_token
                    .clone()
                    .expect("an approved request carries its Session token");
                PollOutcome::Approved(Approved {
                    device,
                    session_token,
                    identity: request.identity.clone(),
                    cookie_pending: !request.cookie_delivered,
                    device_token_pending: !request.token_delivered,
                })
            }
        }
    }

    /// Marks the approved poll's cookie as delivered, so a second poll does not
    /// re-mint one (docs/host-api.md §4.3), and, for a Companion App request,
    /// whether the Device Token was delivered, so it is never minted twice
    /// (issue #93).
    pub(crate) fn mark_delivered(&mut self, id: &str, device_token_delivered: bool) {
        if let Some(request) = self
            .requests
            .iter_mut()
            .find(|request| request.pairing_request_id == id)
        {
            request.cookie_delivered = true;
            request.token_delivered = device_token_delivered;
        }
    }

    /// Approves a pending request (issue #78): creates the Device and its
    /// Session in `devices`/`sessions`, reusing a Companion Device's store
    /// record by its reported identity (§4.2, issue #93). The Device Token is
    /// minted by the poll, never here. An unknown or already-resolved id is an
    /// error. The three maps are separate borrows so the caller's `Pairing` is
    /// not held across the Device/Session mutation.
    ///
    /// Returns the admitted Device id and its Session token, so the caller can
    /// end the Device's replaced Session's stream (issue #118).
    pub(crate) fn approve(
        &mut self,
        id: &str,
        now_ms: u64,
        devices: &mut HashMap<String, Device>,
        sessions: &mut HashMap<String, Session>,
        companion: &mut CompanionDeviceStore,
    ) -> Result<(String, String), PairingActionError> {
        self.sweep(now_ms);
        let index = self
            .requests
            .iter()
            .position(|request| request.pairing_request_id == id)
            .ok_or(PairingActionError::NotFound)?;
        if self.requests[index].state != PairingState::Pending {
            return Err(PairingActionError::AlreadyResolved);
        }

        let browser = self.requests[index].browser.clone();
        let remote_ip = self.requests[index].remote_ip.clone();
        let display_name = self.requests[index].display_name.clone();
        let kind = self.requests[index].kind;
        let identity = self.requests[index].identity.clone();

        // The Device and its Session are created here; the Device Token is not
        // (issue #93): the approved poll mints it, shows it, and only then
        // persists its hash. Nothing about the token is stored before the app
        // has been shown it.
        let (device, _session, token) = if kind == ClientKind::Companion {
            // A known Companion Device re-pairs into its store record — its
            // `device_id`, and the display name as the Host user's rename left
            // it (§4.2); its poll mints no token. An unknown identity pairs as
            // a new Device whose record is still only in memory; the poll
            // persists it with the token's hash before handing the token over
            // (issue #93).
            let record = companion.find(&identity);
            let (device_id, display_name) = match &record {
                Some(record) => {
                    let display_name = devices
                        .get(&record.device_id)
                        .map(|known| known.display_name.clone())
                        .unwrap_or_else(|| record.display_name.clone());
                    (record.device_id.clone(), display_name)
                }
                None => (mint_id("dev_", 6), display_name.clone()),
            };
            registry::admit_companion(
                devices,
                sessions,
                &device_id,
                display_name,
                browser,
                remote_ip,
            )
        } else {
            registry::admit_or_repair(devices, sessions, browser, remote_ip, display_name, kind)
        };

        let request = &mut self.requests[index];
        request.state = PairingState::Approved;
        let device_id = device.device_id.clone();
        request.device = Some(device);
        request.session_token = Some(token.clone());
        request.cookie_delivered = false;
        request.token_delivered = false;
        Ok((device_id, token))
    }

    /// Denies a pending request (issue #78): the client's poll returns denied
    /// and no cookie is ever set. An unknown or already-resolved id is an error.
    pub(crate) fn deny(&mut self, id: &str, now_ms: u64) -> Result<(), PairingActionError> {
        self.sweep(now_ms);
        let request = self
            .requests
            .iter_mut()
            .find(|request| request.pairing_request_id == id)
            .ok_or(PairingActionError::NotFound)?;
        if request.state != PairingState::Pending {
            return Err(PairingActionError::AlreadyResolved);
        }
        request.state = PairingState::Denied;
        Ok(())
    }

    /// The pending requests in arrival order (issue #78). Sweeps first, so the
    /// list applies the same expiry comparison as the poll.
    pub(crate) fn pending(&mut self, now_ms: u64) -> Vec<PendingPairingRequest> {
        self.sweep(now_ms);
        self.requests
            .iter()
            .filter(|request| request.state == PairingState::Pending)
            .map(|request| PendingPairingRequest {
                pairing_request_id: request.pairing_request_id.clone(),
                browser: request.browser.clone(),
                remote_addr: request.remote_addr.clone(),
                display_name: request.display_name.clone(),
                asked_ms: request.asked_ms,
            })
            .collect()
    }

    pub(crate) fn set_expiry_ms(&mut self, ms: u64) {
        self.expiry_ms = ms;
    }

    /// Sweeps every held request: a still-pending one whose `asked_ms + expiry`
    /// has passed moves to `expired`. The one expiry comparison the poll and
    /// the pending list share.
    fn sweep(&mut self, now_ms: u64) {
        let expiry_ms = self.expiry_ms;
        for request in &mut self.requests {
            if request.state == PairingState::Pending
                && now_ms >= request.asked_ms.saturating_add(expiry_ms)
            {
                request.state = PairingState::Expired;
            }
        }
    }

    /// Mints a fresh Pairing Token (issue #58): a 256-bit random, URL-safe value
    /// valid for the configured expiry, replacing any current token. Returns the
    /// value and its expiry.
    pub(crate) fn mint_token(&mut self, now_ms: u64) -> (String, u64) {
        let token = mint_id("", 32);
        let expires_at_ms = now_ms.saturating_add(self.token_expiry_ms);
        self.token = Some((token.clone(), expires_at_ms));
        (token, expires_at_ms)
    }

    /// The live Pairing Token, if any (issue #58): an expired token reads as
    /// absent and is dropped, so the QR never shows one that no longer admits.
    pub(crate) fn token(&mut self, now_ms: u64) -> Option<(String, u64)> {
        let (token, expires_at_ms) = self.token.clone()?;
        if !self.token_is_live(now_ms) {
            self.token = None;
            return None;
        }
        Some((token, expires_at_ms))
    }

    /// Spends the Pairing Token `presented` (issue #58): `true` only when it is
    /// the current, unexpired token, which is then removed so it admits exactly
    /// once. Any other value — used, expired, regenerated or unknown — is
    /// `false` and leaves no valid token behind.
    pub(crate) fn spend_token(&mut self, presented: &str, now_ms: u64) -> bool {
        let Some((token, _expires_at_ms)) = self.token.clone() else {
            return false;
        };
        if !self.token_is_live(now_ms) {
            self.token = None;
            return false;
        }
        if token == presented {
            self.token = None;
            return true;
        }
        false
    }

    /// The one expiry comparison for the Pairing Token: it is live only while
    /// `now_ms` is before its `expires_at_ms`. Both the read and the spend use
    /// it, so they cannot disagree.
    fn token_is_live(&self, now_ms: u64) -> bool {
        matches!(&self.token, Some((_, expires_at_ms)) if now_ms < *expires_at_ms)
    }

    pub(crate) fn clear_token(&mut self) {
        self.token = None;
    }

    pub(crate) fn set_token_expiry_ms(&mut self, ms: u64) {
        self.token_expiry_ms = ms;
    }

    /// Drops the held requests and the Pairing Token: the Stop rule.
    pub(crate) fn clear(&mut self) {
        self.requests.clear();
        self.token = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn request(identity: &str) -> NewRequest {
        NewRequest {
            browser: "Chrome".to_string(),
            remote_addr: "127.0.0.1:5000".to_string(),
            remote_ip: "127.0.0.1".to_string(),
            display_name: "Chrome on 127.0.0.1".to_string(),
            kind: ClientKind::Web,
            identity: identity.to_string(),
        }
    }

    fn disposable_store() -> CompanionDeviceStore {
        let dir = std::env::temp_dir().join(mint_id("pairing-test-", 4));
        CompanionDeviceStore::load(&dir)
    }

    #[test]
    fn hold_returns_a_pollable_pending_request() {
        let mut pairing = Pairing::new();
        let id = pairing.hold(request(""), 1_000);
        assert!(!id.is_empty());
        assert!(matches!(pairing.poll(&id, 1_000), PollOutcome::Pending));
        let pending = pairing.pending(1_000);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].pairing_request_id, id);
    }

    #[test]
    fn approve_creates_a_device_and_moves_the_poll_to_approved() {
        let mut pairing = Pairing::new();
        let id = pairing.hold(request(""), 1_000);
        let mut devices = HashMap::new();
        let mut sessions = HashMap::new();
        let mut store = disposable_store();
        pairing
            .approve(&id, 1_000, &mut devices, &mut sessions, &mut store)
            .expect("a pending request approves");
        assert_eq!(devices.len(), 1);
        assert_eq!(sessions.len(), 1);
        assert!(pairing.pending(1_000).is_empty());
        match pairing.poll(&id, 1_000) {
            PollOutcome::Approved(approved) => {
                assert_eq!(approved.device.display_name, "Chrome on 127.0.0.1");
                assert!(approved.cookie_pending);
            }
            _ => panic!("an approved request polls as approved"),
        }
    }

    #[test]
    fn poll_once_delivers_the_cookie_and_poll_twice_does_not() {
        let mut pairing = Pairing::new();
        let id = pairing.hold(request(""), 1_000);
        let mut devices = HashMap::new();
        let mut sessions = HashMap::new();
        let mut store = disposable_store();
        pairing
            .approve(&id, 1_000, &mut devices, &mut sessions, &mut store)
            .expect("a pending request approves");

        match pairing.poll(&id, 1_000) {
            PollOutcome::Approved(approved) => assert!(approved.cookie_pending),
            _ => panic!("first poll is approved"),
        }
        pairing.mark_delivered(&id, false);
        match pairing.poll(&id, 1_000) {
            PollOutcome::Approved(approved) => assert!(!approved.cookie_pending),
            _ => panic!("second poll is still approved"),
        }
    }

    #[test]
    fn deny_moves_the_poll_to_denied_and_leaves_no_device() {
        let mut pairing = Pairing::new();
        let id = pairing.hold(request(""), 1_000);
        pairing.deny(&id, 1_000).expect("a pending request denies");
        assert!(matches!(pairing.poll(&id, 1_000), PollOutcome::Denied));
        assert!(pairing.pending(1_000).is_empty());
    }

    #[test]
    fn an_expired_request_polls_as_expired() {
        let mut pairing = Pairing::new();
        let id = pairing.hold(request(""), 1_000);
        let later = 1_000 + PAIRING_EXPIRY_MS + 1;
        // No `pending` call in between: the poll's own sweep must have
        // resolved the request before the answer is read.
        assert!(matches!(pairing.poll(&id, later), PollOutcome::Expired));
    }

    #[test]
    fn an_expired_request_cannot_be_approved() {
        let mut pairing = Pairing::new();
        let id = pairing.hold(request(""), 1_000);
        let later = 1_000 + PAIRING_EXPIRY_MS + 1;
        let mut devices = HashMap::new();
        let mut sessions = HashMap::new();
        let mut store = disposable_store();
        // No `pending` or `poll` call in between: `approve`'s own sweep must
        // resolve the request before its pending check, or a request the Host
        // user never saw would be approved here.
        assert_eq!(
            pairing.approve(&id, later, &mut devices, &mut sessions, &mut store),
            Err(PairingActionError::AlreadyResolved)
        );
        assert!(devices.is_empty());
        assert!(sessions.is_empty());
    }

    #[test]
    fn the_pending_list_sweeps_on_its_own() {
        let mut pairing = Pairing::new();
        let id = pairing.hold(request(""), 1_000);
        let later = 1_000 + PAIRING_EXPIRY_MS + 1;
        // No poll before the list: the list's own sweep must drop the request,
        // and the poll afterwards must agree.
        assert!(pairing.pending(later).is_empty());
        assert!(matches!(pairing.poll(&id, later), PollOutcome::Expired));
    }

    #[test]
    fn repeat_calls_stay_consistent_after_expiry() {
        let mut pairing = Pairing::new();
        let id = pairing.hold(request(""), 1_000);
        let later = 1_000 + PAIRING_EXPIRY_MS + 1;

        // Poll, then list, then poll again: every call reads the request as
        // expired, and the approval still refuses it.
        assert!(matches!(pairing.poll(&id, later), PollOutcome::Expired));
        assert!(pairing.pending(later).is_empty());
        assert!(matches!(pairing.poll(&id, later), PollOutcome::Expired));

        let mut devices = HashMap::new();
        let mut sessions = HashMap::new();
        let mut store = disposable_store();
        assert_eq!(
            pairing.approve(&id, later, &mut devices, &mut sessions, &mut store),
            Err(PairingActionError::AlreadyResolved)
        );
        assert!(devices.is_empty());
        assert!(sessions.is_empty());
    }
}
