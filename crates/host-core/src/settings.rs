//! The Host's persisted settings store (issue #50).
//!
//! One JSON file in the user's app-data folder, landed once and reused by the
//! slices that follow (the first-Start firewall flag, the port and adapter, the
//! Approval toggle, and the Transfer queue's concurrency limit). The app-data
//! folder is injectable so a seam-1 test points it at a temporary directory and
//! never touches the real user profile. Writes are atomic: a uniquely named
//! temp file in the same folder is renamed over the target, so a crash or a
//! failed write leaves the previous file intact and no stray temp file behind.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The file the settings live in, inside the app-data folder.
const SETTINGS_FILE: &str = "settings.json";

/// The subfolder of the first Shared Folder the Receive Folder defaults to
/// while the Host user has not chosen one (docs/spec.md).
pub(crate) const RECEIVE_SUBFOLDER: &str = "Received";

/// The default concurrency limit: up to 3 Transfers at once (docs/spec.md).
pub const DEFAULT_CONCURRENCY: u32 = 3;

/// The environment variable that overrides the app-data folder. Tests inject a
/// path instead; the variable is the escape hatch for unusual deployments.
pub const APP_DATA_ENV: &str = "PHONE_PC_FILE_TRANSFER_DATA_DIR";

/// The per-application subfolder of the OS app-data folder.
const APP_DATA_SUBDIR: &str = "phone-pc-file-transfer";

/// The settings the Host persists, in the order they are stored.
///
/// Every path field holds a canonicalized absolute path (see the control-face
/// methods, `docs/spec.md` "Visibility and path safety"). Missing fields fall
/// back to their defaults, so an older or hand-edited file still loads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Settings {
    /// The Shared Folders, in the order the Host user added them.
    #[serde(default)]
    pub(crate) shared_folders: Vec<PathBuf>,
    /// The explicitly chosen Receive Folder; `None` while the Host user has not
    /// chosen one and `<first Shared Folder>\Received` applies.
    #[serde(default)]
    pub(crate) receive_folder: Option<PathBuf>,
    /// The Host's optional password, stored only as an argon2id PHC hash
    /// (issue #56); `None` means no password is set. Never a plaintext
    /// password: "password hash or none" (docs/spec.md, "Lifecycle and
    /// settings").
    #[serde(default)]
    pub(crate) password_hash: Option<String>,
    /// How many Transfers run at once.
    #[serde(default = "default_concurrency")]
    pub(crate) concurrency: u32,
    /// Whether the server starts when the Host launches.
    #[serde(default)]
    pub(crate) start_on_launch: bool,
    /// Whether the first-Start Windows Firewall explanation has been shown
    /// (issue #40). `false` until the first Start records it; every later
    /// Start — in the same run or a fresh launch — skips the explanation.
    #[serde(default)]
    pub(crate) firewall_explanation_seen: bool,
    /// The port the Host prefers on Start (issue #45), or `None` until the Host
    /// user chooses one; the default port ([`crate::DEFAULT_PORT`]) then applies.
    #[serde(default)]
    pub(crate) preferred_port: Option<u16>,
    /// The selected adapter's IPv4 address (issue #45), a stable identity that
    /// survives adapter reordering, or `None` until the Host user chooses one;
    /// the private-LAN default then applies.
    #[serde(default)]
    pub(crate) selected_adapter: Option<std::net::Ipv4Addr>,
}

fn default_concurrency() -> u32 {
    DEFAULT_CONCURRENCY
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            shared_folders: Vec::new(),
            receive_folder: None,
            password_hash: None,
            concurrency: DEFAULT_CONCURRENCY,
            start_on_launch: false,
            firewall_explanation_seen: false,
            preferred_port: None,
            selected_adapter: None,
        }
    }
}

impl Settings {
    /// Loads the settings from `app_data`. A missing or corrupt file falls back
    /// to the defaults without crashing, so a relaunch never dies on a bad file.
    pub(crate) fn load(app_data: &Path) -> Self {
        std::fs::read_to_string(app_data.join(SETTINGS_FILE))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    /// Atomically writes the settings to `app_data`: serialize to a uniquely
    /// named temp file in the same folder, then rename it over the target. If
    /// the rename fails the temp file is removed, leaving the previous settings
    /// file untouched.
    pub(crate) fn save(&self, app_data: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(app_data)?;
        let target = app_data.join(SETTINGS_FILE);
        let temp = app_data.join(format!("{SETTINGS_FILE}.{}.tmp", temp_suffix()));
        let json = serde_json::to_string_pretty(self)
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        std::fs::write(&temp, json)?;
        if let Err(error) = std::fs::rename(&temp, &target) {
            let _ = std::fs::remove_file(&temp);
            return Err(error);
        }
        Ok(())
    }
}

/// A process- and time-unique suffix, so two concurrent saves never share a
/// temp file.
pub(crate) fn temp_suffix() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_nanos())
        .unwrap_or_default();
    format!("{}-{nanos}", std::process::id())
}

/// The folder the Host keeps its settings in when none is injected: the user's
/// app-data folder (docs/spec.md, "Assumed defaults"), overridable by the
/// [`APP_DATA_ENV`] environment variable. Injection through the Host
/// constructor is the test-facing seam; the variable is the deployment escape
/// hatch.
pub fn default_app_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(APP_DATA_ENV) {
        return PathBuf::from(dir);
    }
    os_app_data_folder()
        .unwrap_or_default()
        .join(APP_DATA_SUBDIR)
}

/// The OS's per-user app-data folder.
fn os_app_data_folder() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .or_else(|| std::env::var_os("LOCALAPPDATA"))
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
    }
}
