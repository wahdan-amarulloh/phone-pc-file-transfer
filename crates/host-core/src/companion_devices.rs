//! The persisted store of known Companion App Devices (issue #92).
//!
//! A Companion App Device keeps its Device Token across Host restarts: the
//! Host stores only the SHA-256 hex hash of the token, keyed by the Device's
//! reported identity, so a re-pair recognises the Device and the token route
//! (64-d) can verify a presented token. The plaintext token exists only in the
//! one pair response — never in this file, never in `settings.json`.
//!
//! Writes are atomic, mirroring `settings.rs`: a uniquely named temp file in
//! the same folder is renamed over the target, so a crash or a failed write
//! leaves the previous file intact and no stray temp file behind. The set
//! changes in memory only after the save succeeded, so the caller never hands
//! out a token the Host would forget at the next Start.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};

use crate::settings::temp_suffix;

/// The file the known Companion Devices live in, inside the app-data folder
/// (issue #92). Kept apart from `settings.json`: the Devices' secrets live in
/// their own file, not among the Host's settings.
const COMPANION_DEVICES_FILE: &str = "companion-devices.json";

/// One known Companion App Device as persisted (issue #92).
///
/// `identity` is the Device's reported name — `device_name`, else `model`,
/// trimmed — and is what a re-pair matches on; `display_name` is the mutable
/// name the Host user can change, so a rename never breaks recognition. The
/// token is stored only as its SHA-256 hex hash; the plaintext never reaches
/// the disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CompanionDeviceRecord {
    pub(crate) device_id: String,
    pub(crate) identity: String,
    pub(crate) display_name: String,
    pub(crate) token_hash: String,
}

/// The file's shape: the known Devices in admission order.
#[derive(Debug, Default, Serialize, Deserialize)]
struct StoredDevices {
    devices: Vec<CompanionDeviceRecord>,
}

/// The in-memory Companion Device store, shared by the control face and the
/// network face under a lock.
pub(crate) struct CompanionDeviceStore {
    /// The app-data folder the store file lives in.
    app_data: PathBuf,
    /// The known Devices, in admission order.
    devices: Vec<CompanionDeviceRecord>,
}

/// The store handle shared with the network face.
pub(crate) type SharedCompanionDevices = Arc<Mutex<CompanionDeviceStore>>;

impl CompanionDeviceStore {
    /// Loads the store from `app_data`. A missing or corrupt file loads as
    /// empty, so a relaunch never dies on a bad file (mirroring `settings.rs`).
    pub(crate) fn load(app_data: &Path) -> Self {
        let devices = std::fs::read_to_string(app_data.join(COMPANION_DEVICES_FILE))
            .ok()
            .and_then(|text| serde_json::from_str::<StoredDevices>(&text).ok())
            .map(|stored| stored.devices)
            .unwrap_or_default();
        Self {
            app_data: app_data.to_path_buf(),
            devices,
        }
    }

    /// The known Device whose reported identity is `identity`, if any.
    pub(crate) fn find(&self, identity: &str) -> Option<CompanionDeviceRecord> {
        self.devices
            .iter()
            .find(|record| record.identity == identity)
            .cloned()
    }

    /// The known Device whose stored `token_hash` matches the SHA-256 hex of
    /// the presented Device Token (issue #94, docs/host-api.md §4.4): the
    /// store is the source of truth for the reconnect path. A constant-time
    /// comparison is unnecessary — the digest is not a secret an attacker can
    /// choose freely — so an ordinary string compare does.
    pub(crate) fn find_by_token_hash(&self, hash: &str) -> Option<CompanionDeviceRecord> {
        self.devices
            .iter()
            .find(|record| record.token_hash == hash)
            .cloned()
    }

    /// The known Devices in admission order, for `Host::assemble` to seed the
    /// registry with (issue #94): a known Companion Device exists before any
    /// request.
    pub(crate) fn records(&self) -> Vec<CompanionDeviceRecord> {
        self.devices.clone()
    }

    /// Records `record` — replacing any record with the same identity — and
    /// persists the set atomically BEFORE the change lands in memory: a failed
    /// write leaves both the file and the in-memory set untouched, so the
    /// caller never hands out a token the Host would forget after a Start.
    pub(crate) fn admit(&mut self, record: CompanionDeviceRecord) -> std::io::Result<()> {
        let mut next = StoredDevices {
            devices: self
                .devices
                .iter()
                .filter(|known| known.identity != record.identity)
                .cloned()
                .collect(),
        };
        next.devices.push(record);
        save(&next, &self.app_data)?;
        self.devices = next.devices;
        Ok(())
    }

    /// Deletes the record with `device_id` and persists the set atomically
    /// BEFORE the deletion lands in memory (issue #95, docs/host-api.md §3
    /// "Revocation"): a failed write leaves both the file and the in-memory
    /// set untouched, and the caller — disk-first in `api::revoke_device` —
    /// answers `StoreSave` without mutating the registry either, so the
    /// Device and its token stay fully intact until the Host actually saved
    /// the deletion. Returns whether a record was removed.
    pub(crate) fn remove(&mut self, device_id: &str) -> std::io::Result<bool> {
        if !self
            .devices
            .iter()
            .any(|record| record.device_id == device_id)
        {
            return Ok(false);
        }
        let next = StoredDevices {
            devices: self
                .devices
                .iter()
                .filter(|record| record.device_id != device_id)
                .cloned()
                .collect(),
        };
        save(&next, &self.app_data)?;
        self.devices = next.devices;
        Ok(true)
    }

    /// Renames the record with `device_id` to `display_name` and persists the
    /// set atomically BEFORE the rename lands in memory (issue #95, §4.2's
    /// rename rule): the reported `identity` and the `token_hash` are kept, so
    /// a later pair with the same identity still matches and the stored token
    /// survives. A failed write leaves both the file and the in-memory set
    /// untouched, and the caller — disk-first in `api::rename_device` —
    /// answers `StoreSave` without mutating the registry either, so the old
    /// display name stands everywhere until the Host actually saved. Returns
    /// whether a record was renamed.
    pub(crate) fn rename(&mut self, device_id: &str, display_name: &str) -> std::io::Result<bool> {
        let Some(index) = self
            .devices
            .iter()
            .position(|record| record.device_id == device_id)
        else {
            return Ok(false);
        };
        let mut next = StoredDevices {
            devices: self.devices.clone(),
        };
        next.devices[index].display_name = display_name.to_string();
        save(&next, &self.app_data)?;
        self.devices = next.devices;
        Ok(true)
    }
}

/// Atomically writes the store to `app_data`, mirroring `settings.rs`: a
/// uniquely named temp file in the same folder, renamed over the target; the
/// temp file is removed when the rename fails, leaving the previous store
/// file untouched.
fn save(stored: &StoredDevices, app_data: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(app_data)?;
    let target = app_data.join(COMPANION_DEVICES_FILE);
    let temp = app_data.join(format!("{COMPANION_DEVICES_FILE}.{}.tmp", temp_suffix()));
    let json = serde_json::to_string_pretty(stored)
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    std::fs::write(&temp, json)?;
    if let Err(error) = std::fs::rename(&temp, &target) {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

/// The SHA-256 hex hash of a Device Token: the only form of the token that is
/// ever stored (issue #92).
pub(crate) fn token_hash(token: &str) -> String {
    use sha2::{Digest, Sha256};

    let mut hasher = Sha256::new();
    hasher.update(token.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// Locks the shared store, treating a poisoned lock as the last value so a
/// panicking handler never wedges the Host (mirroring `registry::lock`).
pub(crate) fn lock(state: &SharedCompanionDevices) -> MutexGuard<'_, CompanionDeviceStore> {
    state
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
