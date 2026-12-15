//! The in-memory registry shared by the network and control faces under a lock
//! (issue #77): the Approval toggle, the Device records, the Sessions, the
//! `host_to_device` Transfer rows of file downloads (issue #88) — and, behind
//! the [`pairing`] module (issue #98), the held Pairing requests (issue #78)
//! and the Pairing Token (issue #58).
//!
//! Device records live for the Host run only; the spec persists known
//! *Companion App* Devices, not Web Client ones. Web Client Sessions end when
//! the Host stops, so a cookie from before a Stop is unknown after the next
//! Start. The Approval toggle and the Pairing expiry are in-memory only here;
//! persisting them is a follow-up on the settings store (#50).
//!
//! The registry also owns the committed Settings (issue #100): one value both
//! faces read at runtime, handed over by the control face only after it was
//! saved, so the settings file is merely the adapter that persists it.
//!
//! Expiry is evaluated by [`pairing::Pairing`]: every entry point there sweeps
//! (issue #78), so a pending request whose `asked_ms + expiry` has passed reads
//! as `expired` on the poll and on the pending list, and is not offered for
//! approval; no background timer runs.

use std::path::{Path, PathBuf};
use std::sync::MutexGuard;

use serde::Serialize;

use super::pairing::{self, PollOutcome};
use crate::{
    companion_devices, settings::Settings, ConnectedDevice, DeviceActionError, PairingActionError,
    PendingPairingRequest, TransferActionError, TransferRecord,
};

/// The two clients that can hold a Session (CONTEXT.md): the Web Client, the
/// page a Device opens in its browser, and the Companion App, the Android app
/// running on the Device.
///
/// A `Device` and a `Session` carry this instead of
/// a bare string (issue #97), so the kind is compared as a type; only
/// [`ClientKind::as_str`] knows the wire spelling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClientKind {
    /// The Web Client: a page in a Device's browser, with no Device Storage.
    Web,
    /// The Companion App: the Android app, whose Device Storage the Host may
    /// browse.
    Companion,
}

impl ClientKind {
    /// The contract's spelling for this kind, `"web"` or `"companion"`
    /// (docs/host-api.md §4.2, §4.5). This is the single wire-spelling site:
    /// serialization derives from it, and [`ClientKind::try_from`] reads it
    /// back.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Web => "web",
            Self::Companion => "companion",
        }
    }
}

impl TryFrom<&str> for ClientKind {
    type Error = ();

    /// The inverse of [`ClientKind::as_str`]: parses a client's `client` field
    /// and rejects anything but the two kinds, which the network face answers
    /// as an invalid request (issue #97).
    fn try_from(value: &str) -> Result<Self, Self::Error> {
        if value == Self::Web.as_str() {
            Ok(Self::Web)
        } else if value == Self::Companion.as_str() {
            Ok(Self::Companion)
        } else {
            Err(())
        }
    }
}

impl Serialize for ClientKind {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// A Device known to the Host for this run.
///
/// `kind` names the client: the Web Client or the Companion App. A Web Client
/// Device is identified for re-pairing by its browser family plus remote IP
/// (issue #79); `browser` and `remote_addr` are not serialized — the
/// contract's Device object carries only `device_id`, `display_name` and
/// `kind` (docs/host-api.md §4).
#[derive(Clone, Debug, Serialize)]
pub(crate) struct Device {
    pub(crate) device_id: String,
    pub(crate) display_name: String,
    pub(crate) kind: ClientKind,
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
    pub(crate) kind: ClientKind,
}

/// The state of a Transfer row (issue #88): `running` while the Host writes the
/// response body, `done` once the last byte is written, `paused` when the
/// connection drops mid-response — the row frees its slot and resumes on the
/// next `Range` request for the same file and Session — `failed` when the
/// source changed underneath the response, and `cancelled` when the Host user
/// cancelled it from the control face (issue #119). `done` and `cancelled` are
/// terminal (docs/host-api.md §8.1); `queued` is #12.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TransferState {
    Running,
    Done,
    Paused,
    Failed,
    Cancelled,
}

impl TransferState {
    /// The contract's state name (docs/host-api.md §8.1).
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Done => "done",
            Self::Paused => "paused",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

/// The one `cancelled` reason a control-face cancel records (docs/host-api.md
/// §8.1, issue #119).
pub(crate) const REASON_CANCELLED_BY_USER: &str = "cancelled_by_user";

/// The `failed` reason a Device-reported source change records (docs/host-api.md
/// §6.6, §8.1): `DELETE /api/receive/{id}?reason=source_changed` honours the
/// client's stated reason, so both UIs can explain the Transfer (issue #115).
pub(crate) const REASON_SOURCE_CHANGED: &str = "source_changed";

/// One Transfer row (issue #88 for `host_to_device`, issue #113 for
/// `device_to_host`): a download in flight or paused, or a Device→Host Partial
/// opened on the network face.
///
/// For a `host_to_device` row, `root`, `path`, `size` and `modified_ms` are the
/// resume identity: a later request for the same file and Session continues
/// this row while the source's size and modified time still match
/// (docs/host-api.md §5.3). `bytes` is the file position the Host has reached,
/// starting at the requested range start. For a `device_to_host` row the
/// identity lives in the sidecar on disk; the row only mirrors it
/// (docs/host-api.md §6.3).
pub(crate) struct TransferRow {
    pub(crate) transfer_id: String,
    pub(crate) direction: &'static str,
    pub(crate) name: String,
    /// The name the finished file lands under (issue #113): the source's name
    /// for a download, the assigned final name for a Device→Host Partial.
    pub(crate) final_name: String,
    /// The normalized destination folder under the Receive Folder for a
    /// Device→Host Partial; empty at its root (issue #113).
    pub(crate) final_folder: String,
    pub(crate) size: u64,
    pub(crate) bytes: u64,
    pub(crate) state: TransferState,
    pub(crate) reason: Option<&'static str>,
    pub(crate) device_id: String,
    /// The canonical Shared Folder root the file lives under.
    pub(crate) root: PathBuf,
    /// The file's `/`-joined path under the root.
    pub(crate) path: String,
    /// The source's modified time at row creation, in milliseconds since the
    /// Unix epoch — the ETag's second half.
    pub(crate) modified_ms: u64,
    /// The Folder Transfer group id, `None` for a single-file Transfer
    /// (issue #113).
    pub(crate) folder_transfer_id: Option<String>,
    /// When the row was created, in milliseconds since the Unix epoch
    /// (issue #113).
    pub(crate) created_ms: u64,
}

/// What the network face hands [`Registry::start_transfer`] to start or
/// continue a download's Transfer row (issue #88): the facts the row records,
/// the requested range start, and whether a matching `paused` row may be
/// continued instead of a fresh one.
pub(crate) struct TransferStart<'a> {
    pub(crate) device_id: &'a str,
    pub(crate) root: &'a Path,
    pub(crate) path: &'a str,
    pub(crate) name: &'a str,
    pub(crate) size: u64,
    pub(crate) modified_ms: u64,
    pub(crate) start: u64,
    pub(crate) resume: bool,
    /// When the row is created, in milliseconds since the Unix epoch.
    pub(crate) created_ms: u64,
}

/// What the network face hands [`Registry::open_receive_transfer`] to open or
/// resume a Device→Host Transfer (issue #113): the facts the sidecar recorded
/// and the row mirrors.
pub(crate) struct ReceiveStart<'a> {
    pub(crate) transfer_id: &'a str,
    pub(crate) device_id: &'a str,
    pub(crate) name: &'a str,
    pub(crate) final_name: &'a str,
    pub(crate) final_folder: &'a str,
    pub(crate) size: u64,
    pub(crate) bytes: u64,
    pub(crate) modified_ms: u64,
    pub(crate) created_ms: u64,
}

/// The registry behind [`super::SharedRegistry`].
pub(crate) struct Registry {
    /// The committed Settings, the one value both faces read at runtime
    /// (issue #100). The settings file is only the adapter that persists it:
    /// the control face saves a snapshot and then hands it here, so the Host
    /// keeps no second copy and the network face never drifts from the last
    /// successful save. Seeded once at construction from the loaded file.
    settings: Settings,
    approval_required: bool,
    devices: std::collections::HashMap<String, Device>,
    sessions: std::collections::HashMap<String, Session>,
    /// The held Pairing requests and the Pairing Token (issue #98), behind
    /// [`pairing::Pairing`] so the network face reads a typed outcome and the
    /// control face lists pending requests, never raw fields.
    pairing: pairing::Pairing,
    /// The failed-credential rate limit (issue #57): `max_failures` within
    /// `window_ms` trigger a `block_ms` block. Defaults from
    /// docs/host-api.md §3 (5 within 60 s → 60 s); the control face shortens
    /// them so a seam-1 test observes the block and its expiry quickly.
    rate_limit_max_failures: u32,
    rate_limit_window_ms: u64,
    rate_limit_block_ms: u64,
    /// Per-source-address failed-credential buckets, in memory for the Host run
    /// (issue #57). A restart — `clear_run` on Stop — clears them.
    rate_limit_buckets: std::collections::HashMap<String, RateLimitBucket>,
    /// The Transfer rows of both directions, in creation order: one per `GET`
    /// that reached a streaming body (issue #88) and one per `POST
    /// /api/receive` that opened or resumed a Partial (issue #113), cleared on
    /// `clear_run`. The row's own `direction` says which. A `running`
    /// `host_to_device` row holds one of the settings store's concurrency slots
    /// (#50); a `device_to_host` row holds none yet — the queue and the slot it
    /// will hold are #12 — and the slice accounts for a slot through the row's
    /// state only. Queueing, the network listing and cancel are #54.
    transfers: Vec<TransferRow>,
}

/// A failed-credential bucket for one source address (issue #57).
///
/// `failures` holds the recent failure timestamps (within `window_ms` of now);
/// `blocked_until` is `0` while no block is active and `now + block_ms` while
/// one is. A success clears the bucket; `clear_run` drops every bucket.
#[derive(Default)]
struct RateLimitBucket {
    failures: Vec<u64>,
    blocked_until: u64,
}

impl Registry {
    /// Creates a registry with Approval on by default (docs/host-api.md §3)
    /// and the 5-minute pending-Pairing expiry.
    pub(crate) fn new() -> Self {
        Self {
            settings: Settings::default(),
            approval_required: true,
            devices: std::collections::HashMap::new(),
            sessions: std::collections::HashMap::new(),
            pairing: pairing::Pairing::new(),
            rate_limit_max_failures: RATE_LIMIT_MAX_FAILURES,
            rate_limit_window_ms: RATE_LIMIT_WINDOW_MS,
            rate_limit_block_ms: RATE_LIMIT_BLOCK_MS,
            rate_limit_buckets: std::collections::HashMap::new(),
            transfers: Vec::new(),
        }
    }

    /// The committed Settings (issue #100): cloned so a caller mutates a
    /// candidate snapshot and commits it, never the live value.
    pub(crate) fn settings(&self) -> Settings {
        self.settings.clone()
    }

    /// Replaces the committed Settings (issue #100). The control face calls
    /// this only after the snapshot was saved, so a failed write never reaches
    /// here and the network face keeps serving the last successful save.
    pub(crate) fn set_settings(&mut self, next: Settings) {
        self.settings = next;
    }

    /// The live Shared Folder list (issue #89): canonical absolute paths in the
    /// order the Host user added them. Part of the committed Settings (#100).
    pub(crate) fn shared_folders(&self) -> Vec<PathBuf> {
        self.settings.shared_folders.clone()
    }

    /// Sets the failed-credential rate limit (issue #57): `max_failures` within
    /// `window_ms` trigger a `block_ms` block. The defaults are 5 within 60 s
    /// triggering a 60 s block (docs/host-api.md §3); the control face and
    /// seam-1 tests alike use this normal config hook. In-memory only.
    pub(crate) fn set_rate_limit(&mut self, max_failures: u32, window_ms: u64, block_ms: u64) {
        self.rate_limit_max_failures = max_failures;
        self.rate_limit_window_ms = window_ms;
        self.rate_limit_block_ms = block_ms;
    }

    /// Whether `source_addr` is currently blocked (issue #57), returning the
    /// whole seconds to wait if so. Called *before* the credential is verified,
    /// so a blocked Device learns nothing about whether its guess was right.
    ///
    /// An expired block reads as not blocked; the bucket stays until a success
    /// clears it or `clear_run` drops it, and any new failure prunes stale
    /// timestamps out of the window.
    pub(crate) fn check_rate_limited(&self, source_addr: &str, now_ms: u64) -> Option<u64> {
        let bucket = self.rate_limit_buckets.get(source_addr)?;
        if now_ms >= bucket.blocked_until {
            return None;
        }
        let remaining_ms = bucket.blocked_until - now_ms;
        Some(remaining_ms.div_ceil(1000).max(1))
    }

    /// Records a failed credential check for `source_addr` (issue #57): prunes
    /// failures older than the window, adds this one, and starts a block once
    /// the threshold is reached. A pending/approved/denied/expired Pairing
    /// request never reaches here — only a failed credential check does.
    pub(crate) fn record_failed_credential(&mut self, source_addr: &str, now_ms: u64) {
        let window_start = now_ms.saturating_sub(self.rate_limit_window_ms);
        let threshold = self.rate_limit_max_failures as usize;
        let block_ms = self.rate_limit_block_ms;

        let bucket = self
            .rate_limit_buckets
            .entry(source_addr.to_string())
            .or_default();
        bucket
            .failures
            .retain(|&timestamp| timestamp > window_start);
        bucket.failures.push(now_ms);
        if bucket.failures.len() >= threshold {
            bucket.blocked_until = now_ms.saturating_add(block_ms);
        }
    }

    /// Clears the failed-credential bucket for `source_addr` on a success
    /// (issue #57), so a correct credential resets the count.
    pub(crate) fn reset_rate_limit(&mut self, source_addr: &str) {
        self.rate_limit_buckets.remove(source_addr);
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
    /// caller can verify it after releasing the registry lock. Part of the
    /// committed Settings (#100).
    pub(crate) fn password_hash(&self) -> Option<String> {
        self.settings.password_hash.clone()
    }

    /// Sets how long a Pairing Token stays valid, in milliseconds (issue #58).
    /// The default is 2 minutes (docs/host-api.md §3); the Host window and
    /// seam-1 tests alike use this normal config hook, so a test can shorten
    /// the expiry and observe `invalid_pair_token` without waiting out the real
    /// 2 minutes. Applies to tokens minted afterwards.
    pub(crate) fn set_pairing_token_expiry_ms(&mut self, ms: u64) {
        self.pairing.set_token_expiry_ms(ms);
    }

    /// Mints a fresh Pairing Token (issue #58): a 256-bit random, URL-safe
    /// value valid for the configured expiry, replacing any current token so the
    /// old value is invalid immediately. Returns the value and its expiry.
    pub(crate) fn mint_pairing_token(&mut self, now_ms: u64) -> (String, u64) {
        self.pairing.mint_token(now_ms)
    }

    /// The live Pairing Token, if any: its value and expiry (issue #58).
    ///
    /// An expired token reads as absent and is dropped lazily, so the QR never
    /// shows a token that no longer admits. `None` while no password is set,
    /// after the token is spent, or after a Stop cleared the run.
    pub(crate) fn pairing_token(&mut self, now_ms: u64) -> Option<(String, u64)> {
        self.pairing.token(now_ms)
    }

    /// Spends the Pairing Token `presented` (issue #58): `true` only when it is
    /// the current, unexpired token, which is then removed so it admits exactly
    /// once. Any other value — used, expired, regenerated or unknown — is
    /// `false` and leaves no valid token behind.
    pub(crate) fn spend_pairing_token(&mut self, presented: &str, now_ms: u64) -> bool {
        self.pairing.spend_token(presented, now_ms)
    }

    /// Discards the Pairing Token (issue #58): on `clear_password`, so removing
    /// the password discards the token, and on `clear_run`, so a Stop clears it.
    pub(crate) fn clear_pairing_token(&mut self) {
        self.pairing.clear_token();
    }

    /// Sets the pending-Pairing expiry in milliseconds (issue #78). The Host
    /// window and tests alike use this; the default stays at 5 minutes.
    pub(crate) fn set_pairing_expiry_ms(&mut self, ms: u64) {
        self.pairing.set_expiry_ms(ms);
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
    ///
    /// The work lives in [`admit_or_repair`] over the maps, so
    /// [`pairing::Pairing::approve`] can drive it with disjoint borrows.
    pub(crate) fn admit_or_repair(
        &mut self,
        browser: String,
        remote_ip: String,
        display_name: String,
        kind: ClientKind,
    ) -> (Device, Session, String) {
        admit_or_repair(
            &mut self.devices,
            &mut self.sessions,
            browser,
            remote_ip,
            display_name,
            kind,
        )
    }

    /// Admits a Companion App Device under its stable store `device_id`
    /// (issue #92).
    ///
    /// The Companion Device store owns the identity: a known Device re-pairs
    /// into the same `device_id` whether the Host still holds its record from
    /// this run or recovered it from the store after a Start. A live Session
    /// for the Device is replaced (one Session per Device, §3). Returns the
    /// Device, the new Session, and its cookie token.
    ///
    /// The work lives in [`admit_companion`] over the maps, so
    /// [`pairing::Pairing::approve`] can drive it with disjoint borrows.
    pub(crate) fn admit_companion(
        &mut self,
        device_id: &str,
        display_name: String,
        browser: String,
        remote_ip: String,
    ) -> (Device, Session, String) {
        admit_companion(
            &mut self.devices,
            &mut self.sessions,
            device_id,
            display_name,
            browser,
            remote_ip,
        )
    }

    /// Records a Companion Device known to the Host without any Session
    /// (issue #94): `Host::assemble` and `start` seed the registry from the
    /// persisted Companion Device store, so a known Companion Device exists
    /// before any request and a token sign-in or re-pair keeps the same
    /// `device_id` and the Host user's rename — but the device_token is not a
    /// Session, so the Device stays off the connected list until it actually
    /// opens one (docs/host-api.md §3). A record the registry already holds is
    /// left untouched, so a live Session's cookie and address survive a
    /// re-seed.
    pub(crate) fn seed_companion_device(&mut self, device_id: &str, display_name: String) {
        if self.devices.contains_key(device_id) {
            return;
        }
        self.devices.insert(
            device_id.to_string(),
            Device {
                device_id: device_id.to_string(),
                display_name,
                kind: ClientKind::Companion,
                browser: String::new(),
                remote_addr: String::new(),
            },
        );
    }
}

/// Admits a Device and mints its Session over the maps (issue #79's re-pair
/// identity), for [`Registry::admit_or_repair`] and
/// [`pairing::Pairing::approve`], so the caller can pass disjoint borrows.
pub(crate) fn admit_or_repair(
    devices: &mut std::collections::HashMap<String, Device>,
    sessions: &mut std::collections::HashMap<String, Session>,
    browser: String,
    remote_ip: String,
    display_name: String,
    kind: ClientKind,
) -> (Device, Session, String) {
    let existing = if kind == ClientKind::Web {
        devices
            .values()
            .find(|device| {
                device.kind == ClientKind::Web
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
            sessions.retain(|_, session| session.device_id != existing.device_id);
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
            devices.insert(device.device_id.clone(), device.clone());
            device
        }
    };

    let session = Session {
        session_id: super::mint_id("ses_", 8),
        device_id: device.device_id.clone(),
        kind,
    };
    let token = super::mint_id("", 32);
    sessions.insert(token.clone(), session.clone());
    (device, session, token)
}

/// Admits a Companion App Device under its stable store `device_id` over the
/// maps (issue #92), for [`Registry::admit_companion`] and
/// [`pairing::Pairing::approve`].
pub(crate) fn admit_companion(
    devices: &mut std::collections::HashMap<String, Device>,
    sessions: &mut std::collections::HashMap<String, Session>,
    device_id: &str,
    display_name: String,
    browser: String,
    remote_ip: String,
) -> (Device, Session, String) {
    let device = ensure_companion_device(devices, device_id, display_name, browser, remote_ip);

    // One Session per Device: the old token becomes unknown.
    sessions.retain(|_, session| session.device_id != device.device_id);
    let session = Session {
        session_id: super::mint_id("ses_", 8),
        device_id: device.device_id.clone(),
        kind: ClientKind::Companion,
    };
    let token = super::mint_id("", 32);
    sessions.insert(token.clone(), session.clone());
    (device, session, token)
}

/// The Companion Device under its stable store `device_id` in `devices`: the
/// existing record is returned as-is, so a seeded record's real `remote_addr`
/// from a live Session is not overwritten; a new record carries the values the
/// admission observed.
fn ensure_companion_device(
    devices: &mut std::collections::HashMap<String, Device>,
    device_id: &str,
    display_name: String,
    browser: String,
    remote_ip: String,
) -> Device {
    if let Some(existing) = devices.get_mut(device_id) {
        // The record is live: replace a seeded empty address with the address
        // this admission came from, so the connected list reports the real one
        // after a token reconnect (issue #94).
        existing.remote_addr = remote_ip;
        return existing.clone();
    }
    let device = Device {
        device_id: device_id.to_string(),
        display_name,
        kind: ClientKind::Companion,
        browser,
        remote_addr: remote_ip,
    };
    devices.insert(device.device_id.clone(), device.clone());
    device
}

impl Registry {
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
                        kind: device.kind.as_str().to_string(),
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

    /// Starts a `host_to_device` Transfer row for a file download (issue
    /// #88), returning its opaque id: a fresh row is `running` with `bytes` at
    /// the requested range start, and the streaming body counts it up as the
    /// Host writes. When `start.resume` is set, the most recent `paused` row
    /// for the same Device, root, file, size and modified time is continued
    /// instead — same `transfer_id`, `bytes` rebased to the requested start,
    /// reason cleared (docs/host-api.md §5.3). `HEAD` never reaches here, and a
    /// zero-length body does not either.
    pub(crate) fn start_transfer(&mut self, start: &TransferStart<'_>) -> String {
        if start.resume {
            // Continue the most recent paused row for this file, rebasing its
            // offset to the requested start (issue #88).
            if let Some(row) = self.transfers.iter_mut().rev().find(|row| {
                row.state == TransferState::Paused
                    && row.device_id == start.device_id
                    && row.root == start.root
                    && row.path == start.path
                    && row.size == start.size
                    && row.modified_ms == start.modified_ms
            }) {
                row.state = TransferState::Running;
                row.bytes = start.start;
                row.reason = None;
                return row.transfer_id.clone();
            }
        }
        let transfer_id = super::mint_id("t_", 8);
        self.transfers.push(TransferRow {
            transfer_id: transfer_id.clone(),
            direction: "host_to_device",
            name: start.name.to_string(),
            final_name: start.name.to_string(),
            final_folder: String::new(),
            size: start.size,
            bytes: start.start,
            state: TransferState::Running,
            reason: None,
            device_id: start.device_id.to_string(),
            root: start.root.to_path_buf(),
            path: start.path.to_string(),
            modified_ms: start.modified_ms,
            folder_transfer_id: None,
            created_ms: start.created_ms,
        });
        transfer_id
    }

    /// Opens or resumes a `device_to_host` Transfer row for the Receive Folder
    /// (issue #113): a fresh open pushes a `running` row with the sidecar's
    /// fresh values, and a resume rehydrates the row the sidecar names,
    /// preserving its `transfer_id`, `bytes` and `created_ms`. A row the run
    /// already holds (a second POST with the same identity) is brought back to
    /// `running` with the sidecar's held bytes and no reason, and never
    /// duplicated; its other fields already describe the same Partial.
    pub(crate) fn open_receive_transfer(&mut self, start: &ReceiveStart<'_>) {
        if let Some(row) = self
            .transfers
            .iter_mut()
            .find(|row| row.transfer_id == start.transfer_id)
        {
            row.state = TransferState::Running;
            row.bytes = start.bytes;
            row.reason = None;
            return;
        }
        self.transfers.push(TransferRow {
            transfer_id: start.transfer_id.to_string(),
            direction: "device_to_host",
            name: start.name.to_string(),
            final_name: start.final_name.to_string(),
            final_folder: start.final_folder.to_string(),
            size: start.size,
            bytes: start.bytes,
            state: TransferState::Running,
            reason: None,
            device_id: start.device_id.to_string(),
            // A Device→Host row carries no Shared Folder source; the identity
            // lives in the sidecar, and this row mirrors it (issue #113).
            root: PathBuf::new(),
            path: String::new(),
            modified_ms: start.modified_ms,
            folder_transfer_id: None,
            created_ms: start.created_ms,
        });
    }

    /// Counts the bytes a streaming body has written for `transfer_id` (issue
    /// #88), moving the row to `done` when the last byte of the response has
    /// been written. A row that is no longer `running` — cleared by a Stop or
    /// already settled — is left alone (returning `None`); the new Transfer
    /// record is returned so the Progress Feed can publish the `progress` and
    /// `transfer` events (issue #117).
    pub(crate) fn advance_transfer(
        &mut self,
        transfer_id: &str,
        written: u64,
        done: bool,
    ) -> Option<TransferRecord> {
        let row = self
            .transfers
            .iter_mut()
            .find(|row| row.transfer_id == transfer_id)?;
        if row.state != TransferState::Running {
            return None;
        }
        row.bytes += written;
        if done {
            row.state = TransferState::Done;
        }
        Some(record_of(row))
    }

    /// Pauses `transfer_id` (issue #88): the connection dropped mid-response,
    /// so the row leaves `running` — freeing its concurrency slot — and waits
    /// for the next `Range` request for the same file and Session to continue
    /// it (docs/host-api.md §5.3). A row that is not `running` (already done,
    /// failed, or cleared by a Stop) is left alone and returns `None`; the new
    /// record is returned so the Progress Feed can publish the `transfer` event
    /// (issue #117).
    ///
    /// The same call pauses a Device→Host row whose `PUT` ended early (issue
    /// #114): the Partial and its sidecar stay, the row keeps the bytes it
    /// holds, and `POST /api/receive` re-opens it at that offset.
    pub(crate) fn pause_transfer(
        &mut self,
        transfer_id: &str,
        reason: &'static str,
    ) -> Option<TransferRecord> {
        let row = self
            .transfers
            .iter_mut()
            .find(|row| row.transfer_id == transfer_id)?;
        if row.state != TransferState::Running {
            return None;
        }
        row.state = TransferState::Paused;
        row.reason = Some(reason);
        Some(record_of(row))
    }

    /// Fails `transfer_id` (issue #88): the source changed while the Host was
    /// serving, so the row leaves `running` with the given reason and keeps the
    /// bytes written so far (docs/host-api.md §8.1). A row that is not `running`
    /// — already done, paused, or cleared by a Stop — is left alone and returns
    /// `None`; the new record is returned so the Progress Feed can publish the
    /// `transfer` event (issue #117).
    pub(crate) fn fail_transfer(
        &mut self,
        transfer_id: &str,
        reason: &'static str,
    ) -> Option<TransferRecord> {
        let row = self
            .transfers
            .iter_mut()
            .find(|row| row.transfer_id == transfer_id)?;
        if row.state != TransferState::Running {
            return None;
        }
        row.state = TransferState::Failed;
        row.reason = Some(reason);
        Some(record_of(row))
    }

    /// Counts the bytes a `PUT /api/receive/{transfer_id}` body has written
    /// into a Device→Host Partial (issue #114): the row's `bytes` follows the
    /// sidecar's durable count and never decreases (docs/host-api.md §8.1). A
    /// row that left `running` is left alone and returns `None`, the same rule
    /// [`Registry::advance_transfer`] applies to a download.
    pub(crate) fn advance_receive_bytes(
        &mut self,
        transfer_id: &str,
        bytes: u64,
    ) -> Option<TransferRecord> {
        let row = self
            .transfers
            .iter_mut()
            .find(|row| row.transfer_id == transfer_id)?;
        if row.state != TransferState::Running {
            return None;
        }
        row.bytes = row.bytes.max(bytes);
        Some(record_of(row))
    }

    /// Settles a Device→Host Transfer whose Partial was renamed into place
    /// (issue #114): the row is `done` with `bytes == size`, and the name the
    /// file actually landed under is recorded — a `final_name` taken since it
    /// was assigned is reported under its fresh `(n)` successor (docs/host-api.md
    /// §6.4). A row that left `running` is left alone and returns `None`.
    pub(crate) fn complete_receive_transfer(
        &mut self,
        transfer_id: &str,
        final_name: &str,
    ) -> Option<TransferRecord> {
        let row = self
            .transfers
            .iter_mut()
            .find(|row| row.transfer_id == transfer_id)?;
        if row.state != TransferState::Running {
            return None;
        }
        row.bytes = row.size;
        row.final_name = final_name.to_string();
        row.state = TransferState::Done;
        row.reason = None;
        Some(record_of(row))
    }

    /// Cancels a running `host_to_device` Transfer from the control face (issue
    /// #119, docs/spec.md 55, docs/host-api.md §9.3): the row becomes
    /// `cancelled` with reason `cancelled_by_user` and keeps the bytes written
    /// so far, and the streaming response stops at its next poll. The new record
    /// is returned so the caller can publish the final `transfer` event.
    ///
    /// Only `running` moves to `cancelled` (docs/host-api.md §8.1's state set).
    /// An id with no row is [`TransferActionError::NotFound`]; `done` and
    /// `cancelled` are terminal and answer [`TransferActionError::Closed`]
    /// without changing the row; a `paused` or `failed` row, or a
    /// `device_to_host` row (whose cancel deletes its Partial, #112), cannot be
    /// cancelled here and answers [`TransferActionError::NotCancellable`]. No
    /// path panics.
    pub(crate) fn cancel_transfer(
        &mut self,
        transfer_id: &str,
    ) -> Result<TransferRecord, TransferActionError> {
        let Some(row) = self
            .transfers
            .iter_mut()
            .find(|row| row.transfer_id == transfer_id)
        else {
            return Err(TransferActionError::NotFound);
        };
        match row.state {
            // A running download is the one cancellable row: the Host owns the
            // response that is writing it.
            TransferState::Running if row.direction == "host_to_device" => {
                row.state = TransferState::Cancelled;
                row.reason = Some(REASON_CANCELLED_BY_USER);
                Ok(record_of(row))
            }
            TransferState::Running => Err(TransferActionError::NotCancellable),
            TransferState::Done | TransferState::Cancelled => Err(TransferActionError::Closed),
            TransferState::Paused | TransferState::Failed => {
                Err(TransferActionError::NotCancellable)
            }
        }
    }

    /// Whether `transfer_id` was cancelled from the control face (issue #119).
    /// The streaming body checks this before each poll's read, so a cancelled
    /// Transfer writes and counts no further byte.
    pub(crate) fn is_cancelled(&self, transfer_id: &str) -> bool {
        self.transfers
            .iter()
            .find(|row| row.transfer_id == transfer_id)
            .is_some_and(|row| row.state == TransferState::Cancelled)
    }

    /// Cancels a `device_to_host` Transfer on its Device's `DELETE
    /// /api/receive/{transfer_id}` (issue #115, docs/host-api.md §6.6): with
    /// the default reason the row becomes `cancelled` with reason
    /// `cancelled_by_user`; with the Device-reported `source_changed` it
    /// becomes `failed` with `source_changed`. The bytes held are kept.
    ///
    /// A `running`, `paused` or `failed` row may be cancelled; a `done` row is
    /// terminal and keeps its finished file (the route answers 409
    /// `transfer_closed` before calling this), and a `cancelled` row is already
    /// removed. A row that is not found, or that belongs to another direction,
    /// returns `None` and the route answers 404.
    pub(crate) fn cancel_receive_transfer(
        &mut self,
        transfer_id: &str,
        source_changed: bool,
    ) -> Option<TransferRecord> {
        let row = self
            .transfers
            .iter_mut()
            .find(|row| row.transfer_id == transfer_id)?;
        if row.direction != "device_to_host" {
            return None;
        }
        match row.state {
            TransferState::Running | TransferState::Paused | TransferState::Failed => {}
            TransferState::Done | TransferState::Cancelled => return None,
        }
        if source_changed {
            row.state = TransferState::Failed;
            row.reason = Some(REASON_SOURCE_CHANGED);
        } else {
            row.state = TransferState::Cancelled;
            row.reason = Some(REASON_CANCELLED_BY_USER);
        }
        Some(record_of(row))
    }

    /// One Transfer row by id (issue #117), for the feed to publish the current
    /// record after a state change.
    pub(crate) fn transfer_record(&self, transfer_id: &str) -> Option<TransferRecord> {
        self.transfers
            .iter()
            .find(|row| row.transfer_id == transfer_id)
            .map(record_of)
    }

    /// The Transfer rows in creation order (issue #88), as the control face
    /// reports them.
    pub(crate) fn transfer_records(&self) -> Vec<TransferRecord> {
        self.transfers.iter().map(record_of).collect()
    }

    /// Ends every Session, drops every Device record and every Pairing request,
    /// discards the Pairing Token, clears the failed-credential buckets and
    /// drops every Transfer row (issue #88). Called on `stop`, so a cookie from
    /// before a Stop is unknown after the next Start, a QR token from a
    /// previous run is rejected (issue #58), a restart clears the rate limit
    /// (issue #57), and a download interrupted by the Stop leaves no row.
    ///
    /// Settings deliberately survive `clear_run` (issue #100): they outlive the
    /// run (CONTEXT.md, "Settings"). Clearing the whole Settings value here
    /// would make the next Start serve no Shared Folders and forget the
    /// password until relaunch, so this only ever clears run-scoped state.
    pub(crate) fn clear_run(&mut self) {
        self.devices.clear();
        self.sessions.clear();
        self.pairing.clear();
        self.rate_limit_buckets.clear();
        self.transfers.clear();
    }

    /// Holds a new Pairing request (issue #78), returning the pairing request id
    /// the poll secret uses. It becomes pending and is offered for approval
    /// until the expiry passes.
    pub(crate) fn hold_pairing_request(
        &mut self,
        request: pairing::NewRequest,
        now_ms: u64,
    ) -> String {
        self.pairing.hold(request, now_ms)
    }

    /// The answer to a Pairing poll (docs/host-api.md §4.3): a typed outcome so
    /// the route never reads a held request's fields. An unknown id reads as
    /// [`PollOutcome::Unknown`].
    pub(crate) fn poll_pairing_request(
        &mut self,
        pairing_request_id: &str,
        now_ms: u64,
    ) -> PollOutcome {
        self.pairing.poll(pairing_request_id, now_ms)
    }

    /// Marks the approved poll's cookie as delivered, so a second poll does
    /// not re-mint one (docs/host-api.md §4.3), and, for a Companion App
    /// request, whether the Device Token was delivered, so it is never minted
    /// twice (issue #93).
    pub(crate) fn mark_delivered(&mut self, pairing_request_id: &str, token_delivered: bool) {
        self.pairing
            .mark_delivered(pairing_request_id, token_delivered);
    }

    /// The pending Pairing requests in arrival order (issue #78), with any
    /// lazily expired requests left out: they are not offered for approval.
    pub(crate) fn pending_pairing_requests(&mut self, now_ms: u64) -> Vec<PendingPairingRequest> {
        self.pairing.pending(now_ms)
    }

    /// Approves a pending Pairing request (issue #78): creates the Device and
    /// its Session, and moves the request to `approved`, so the next poll sets
    /// the cookie. The Device Token is minted by the poll, never here
    /// (issue #93). An unknown or already-resolved id is an error, never a
    /// panic.
    ///
    /// Returns the admitted Device id and its new Session token, so the caller
    /// can end the Device's replaced Session's stream (issue #118).
    ///
    /// The held requests live in `self.pairing` while the Device and Session
    /// maps stay on `Registry`; [`pairing::Pairing::approve`] takes the three as
    /// separate `&mut` borrows, so no borrow error is "fixed" by widening
    /// visibility or moving state back.
    pub(crate) fn approve_pairing_request(
        &mut self,
        companion_devices: &mut companion_devices::CompanionDeviceStore,
        pairing_request_id: &str,
        now_ms: u64,
    ) -> Result<(String, String), PairingActionError> {
        self.pairing.approve(
            pairing_request_id,
            now_ms,
            &mut self.devices,
            &mut self.sessions,
            companion_devices,
        )
    }

    /// Denies a pending Pairing request (issue #78): the client's poll
    /// returns `denied` and no cookie is ever set. An unknown or
    /// already-resolved id is an error, never a panic.
    pub(crate) fn deny_pairing_request(
        &mut self,
        pairing_request_id: &str,
        now_ms: u64,
    ) -> Result<(), PairingActionError> {
        self.pairing.deny(pairing_request_id, now_ms)
    }
}

/// The public Transfer record for one row (issue #88), the shape the control
/// face reports and the Progress Feed publishes (issue #117).
fn record_of(row: &TransferRow) -> TransferRecord {
    TransferRecord {
        transfer_id: row.transfer_id.clone(),
        direction: row.direction,
        name: row.name.clone(),
        final_name: row.final_name.clone(),
        final_folder: row.final_folder.clone(),
        size: row.size,
        bytes: row.bytes,
        state: row.state.as_str(),
        reason: row.reason,
        device_id: row.device_id.clone(),
        folder_transfer_id: row.folder_transfer_id.clone(),
        created_ms: row.created_ms,
    }
}

/// The default failed-credential threshold: 5 failures within the window
/// (docs/host-api.md §3).
const RATE_LIMIT_MAX_FAILURES: u32 = 5;

/// The default failure-counting window: 60 seconds (docs/host-api.md §3).
const RATE_LIMIT_WINDOW_MS: u64 = 60 * 1000;

/// The default block duration: 60 seconds (docs/host-api.md §3).
const RATE_LIMIT_BLOCK_MS: u64 = 60 * 1000;

/// Locks the shared registry, treating a poisoned lock as the last value so a
/// panicking handler never wedges the Host.
pub(crate) fn lock(state: &super::SharedRegistry) -> MutexGuard<'_, Registry> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::ClientKind;

    #[test]
    fn client_kind_round_trips_and_rejects_unknown() {
        for kind in [ClientKind::Web, ClientKind::Companion] {
            assert_eq!(ClientKind::try_from(kind.as_str()), Ok(kind));
        }
        assert!(ClientKind::try_from("browser").is_err());
    }
}
