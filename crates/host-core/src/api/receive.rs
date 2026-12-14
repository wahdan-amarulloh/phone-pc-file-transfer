//! The Receive Folder's Device→Host Partial store (issue #113,
//! docs/host-api.md §6.1–§6.3).
//!
//! A Partial is the unfinished file in the Receive Folder plus a sidecar the
//! Host keeps in its own hidden folder there. The sidecar records the six
//! identity fields (the Device, the source `name`, the optional `source_path`,
//! the `size`, the `modified_ms`, and the destination `folder`), the assigned
//! `final_name`, the bytes held and `created_ms`; it is written atomically and
//! survives a Host restart, so the Companion App can re-send with the same
//! identity and continue from the bytes the Host holds.
//!
//! The sidecar is Host state, not a client document: its location and format
//! are internal, and a corrupt one is ignored as a non-match, never a crash.
//! Matching is exact on all six fields; any difference — including a
//! `source_path` present where none was recorded, or the reverse — is a fresh
//! Transfer.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::path_safety::PathError;
use crate::settings::temp_suffix;

/// The hidden folder under the Receive Folder that holds the Partials and
/// their sidecars. Host-internal: the contract never names it, and tests assert
/// observable behavior only.
const PARTIALS_DIR: &str = ".host-partials";

/// The persisted sidecar of one Partial (issue #113): everything the Host
/// needs to match a resume query and continue the Transfer after a restart.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sidecar {
    transfer_id: String,
    device_id: String,
    /// The Device-side source name, as the request carried it.
    name: String,
    /// The Device-side source path, opaque and never canonicalized on the Host.
    #[serde(default)]
    source_path: Option<String>,
    size: u64,
    modified_ms: u64,
    /// The normalized destination folder under the Receive Folder, `/`-joined;
    /// empty for its root.
    folder: String,
    /// The final name assigned once at creation, before any bytes arrived.
    final_name: String,
    /// The bytes the Host holds.
    bytes: u64,
    created_ms: u64,
}

/// The six identity fields a resume matches on (docs/host-api.md §6.1). The
/// `folder` is the normalized destination, empty for the Receive Folder root.
pub(crate) struct Identity<'a> {
    pub(crate) device_id: &'a str,
    pub(crate) name: &'a str,
    pub(crate) source_path: Option<&'a str>,
    pub(crate) size: u64,
    pub(crate) modified_ms: u64,
    pub(crate) folder: &'a str,
}

/// A Partial a resume query matched (docs/host-api.md §6.2).
pub(crate) struct Match {
    pub(crate) transfer_id: String,
    pub(crate) bytes: u64,
    pub(crate) final_name: String,
}

/// The outcome of opening or resuming a Transfer (docs/host-api.md §6.3):
/// every field the §8.1 Transfer object plus `final_folder` needs.
pub(crate) struct Opened {
    /// `true` for a fresh Transfer (201), `false` for a resumed Partial (200).
    pub(crate) fresh: bool,
    pub(crate) transfer_id: String,
    pub(crate) name: String,
    pub(crate) bytes: u64,
    pub(crate) final_name: String,
    /// The normalized destination folder; empty at the root.
    pub(crate) folder: String,
    pub(crate) created_ms: u64,
}

/// Why an open or a query failed, mapped by the network face onto the
/// contract's responses.
#[derive(Debug)]
pub(crate) enum ReceiveError {
    /// 400 `invalid_path`: a malformed destination segment.
    InvalidPath,
    /// 403 `outside_root`: a destination that resolves outside the Receive
    /// Folder, including through a link.
    OutsideRoot,
    /// 507 `storage_full`: the Receive Folder, a destination folder, the
    /// Partial file or the sidecar could not be created.
    Storage,
}

impl From<PathError> for ReceiveError {
    fn from(error: PathError) -> Self {
        match error {
            PathError::InvalidPath => ReceiveError::InvalidPath,
            PathError::OutsideRoot | PathError::NotFound => ReceiveError::OutsideRoot,
        }
    }
}

/// The resume byte query (docs/host-api.md §6.2): the Partial matching all six
/// identity fields, or `None`. A destination folder that does not exist simply
/// finds no match; one that escapes the Receive Folder — including through a
/// symlink or junction — is refused.
pub(crate) fn find(
    root: &Path,
    segments: &[String],
    identity: &Identity<'_>,
) -> Result<Option<Match>, ReceiveError> {
    // A missing Receive Folder holds no sidecar: no match, not an error.
    let Ok(canonical_root) = dunce::canonicalize(root) else {
        return Ok(None);
    };
    // A folder that does not exist finds no match; one that exists but escapes
    // is refused by [`resolve`].
    if resolve(&canonical_root, segments, false)?.is_none() {
        return Ok(None);
    }
    let sidecars = load_sidecars(&canonical_root);
    Ok(
        matching(&sidecars, identity, &canonical_root).map(|sidecar| Match {
            transfer_id: sidecar.transfer_id.clone(),
            bytes: sidecar.bytes,
            final_name: sidecar.final_name.clone(),
        }),
    )
}

/// Opens a fresh Transfer or resumes the matching Partial (docs/host-api.md
/// §6.3). Creates the missing destination folder components under the canonical
/// Receive Folder, refusing any existing component that resolves outside it. A
/// fresh open assigns `final_name` once — never colliding with an existing file
/// or folder, or another Partial's final name in the same folder — creates the
/// empty Partial file and its sidecar, and mints the `transfer_id`. The caller
/// serializes calls, so two concurrent requests cannot both create one.
pub(crate) fn open(
    root: &Path,
    segments: &[String],
    identity: &Identity<'_>,
    now_ms: u64,
) -> Result<Opened, ReceiveError> {
    std::fs::create_dir_all(root).map_err(|_| ReceiveError::Storage)?;
    let canonical_root = dunce::canonicalize(root).map_err(|_| ReceiveError::Storage)?;

    let destination = resolve(&canonical_root, segments, true)?.expect("create resolves");

    // A resume keeps the sidecar's identity untouched.
    let sidecars = load_sidecars(&canonical_root);
    if let Some(sidecar) = matching(&sidecars, identity, &canonical_root) {
        return Ok(Opened {
            fresh: false,
            transfer_id: sidecar.transfer_id.clone(),
            name: sidecar.name.clone(),
            bytes: sidecar.bytes,
            final_name: sidecar.final_name.clone(),
            folder: sidecar.folder.clone(),
            created_ms: sidecar.created_ms,
        });
    }

    // Fresh Transfer: assign the final name before any byte arrives, so a
    // retry keeps the same collision-renamed name (docs/host-api.md §6.1).
    let reserved: HashSet<String> = sidecars
        .iter()
        .filter(|sidecar| sidecar.folder == identity.folder)
        .map(|sidecar| sidecar.final_name.to_lowercase())
        .collect();
    let final_name = assign_final_name(&destination, identity.name, &reserved);

    let transfer_id = super::mint_id("t_", 8);
    let sidecar = Sidecar {
        transfer_id: transfer_id.clone(),
        device_id: identity.device_id.to_string(),
        name: identity.name.to_string(),
        source_path: identity.source_path.map(str::to_string),
        size: identity.size,
        modified_ms: identity.modified_ms,
        folder: identity.folder.to_string(),
        final_name: final_name.clone(),
        bytes: 0,
        created_ms: now_ms,
    };

    let partial = partial_path(&canonical_root, &transfer_id);
    std::fs::create_dir_all(partials_dir(&canonical_root)).map_err(|_| ReceiveError::Storage)?;
    std::fs::write(&partial, b"").map_err(|_| ReceiveError::Storage)?;
    if let Err(_error) = save_sidecar(&canonical_root, &sidecar) {
        // Nothing half-created: the Partial without its sidecar is not a
        // resumable Transfer, so take it back.
        let _ = std::fs::remove_file(&partial);
        return Err(ReceiveError::Storage);
    }

    Ok(Opened {
        fresh: true,
        transfer_id,
        name: sidecar.name,
        bytes: sidecar.bytes,
        final_name,
        folder: sidecar.folder,
        created_ms: sidecar.created_ms,
    })
}

/// Whether `name` is a single plain file name (docs/host-api.md §6.3): no
/// separator, not empty, not `.` or `..`. Illegal Windows characters are #11's
/// substitution, not a refusal.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\\')
}

/// Resolves the destination for `segments` under the canonical `root`.
///
/// Every existing component is canonicalized and must stay under the root, so a
/// symlink or junction cannot carry the destination out; a component that does
/// not exist ends the walk — the remaining segments are created by the caller
/// for a `create` request, or the destination simply does not exist for a
/// query. `None` is "the destination does not exist"; `Ok(Some(..))` is its
/// canonical path.
fn resolve(
    root: &Path,
    segments: &[String],
    create: bool,
) -> Result<Option<PathBuf>, ReceiveError> {
    let mut current = root.to_path_buf();
    for (index, segment) in segments.iter().enumerate() {
        current.push(segment);
        match std::fs::symlink_metadata(&current) {
            Ok(_) => {
                // The component exists (a link is metadata without following):
                // canonicalize it and refuse anything that lands outside.
                let canonical =
                    dunce::canonicalize(&current).map_err(|_| ReceiveError::OutsideRoot)?;
                if !canonical.starts_with(root) {
                    return Err(ReceiveError::OutsideRoot);
                }
                current = canonical;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                // First missing component: everything after it would be
                // created inside it, so the walk stops here.
                let mut missing = current.clone();
                for segment in &segments[index + 1..] {
                    missing.push(segment);
                }
                if !create {
                    return Ok(None);
                }
                std::fs::create_dir_all(&missing).map_err(|_| ReceiveError::Storage)?;
                let canonical = dunce::canonicalize(&missing).map_err(|_| ReceiveError::Storage)?;
                if !canonical.starts_with(root) {
                    // A race moved the folder out between the create and the
                    // canonicalize: refuse it.
                    return Err(ReceiveError::OutsideRoot);
                }
                return Ok(Some(canonical));
            }
            Err(_) => return Err(ReceiveError::OutsideRoot),
        }
    }
    Ok(Some(current))
}

/// The Partial matching all six identity fields, or `None`. A sidecar whose
/// Partial file is gone (deleted while the Host was down) is not a resumable
/// Transfer and is skipped.
fn matching<'a>(
    sidecars: &'a [Sidecar],
    identity: &Identity<'_>,
    root: &Path,
) -> Option<&'a Sidecar> {
    sidecars.iter().find(|sidecar| {
        sidecar.device_id == identity.device_id
            && sidecar.name == identity.name
            && sidecar.source_path.as_deref() == identity.source_path
            && sidecar.size == identity.size
            && sidecar.modified_ms == identity.modified_ms
            && sidecar.folder == identity.folder
            && partial_path(root, &sidecar.transfer_id).is_file()
    })
}

/// Every parsable sidecar under `root`'s partials folder. A corrupt sidecar —
/// truncated JSON, an unknown shape — is ignored as a non-match, never a
/// crash; its file stays until the cleanup slice removes it.
fn load_sidecars(root: &Path) -> Vec<Sidecar> {
    let Ok(entries) = std::fs::read_dir(partials_dir(root)) else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let path = entry.path();
            if path.extension()?.to_str()? != "json" {
                return None;
            }
            let text = std::fs::read_to_string(&path).ok()?;
            serde_json::from_str(&text).ok()
        })
        .collect()
}

/// Writes the sidecar atomically: a uniquely named temp file in the same
/// folder, renamed over the target — the settings store's pattern — so a crash
/// or a failed write leaves the previous sidecar intact.
fn save_sidecar(root: &Path, sidecar: &Sidecar) -> std::io::Result<()> {
    let directory = partials_dir(root);
    std::fs::create_dir_all(&directory)?;
    let target = directory.join(format!("{}.json", sidecar.transfer_id));
    let temp = directory.join(format!(
        "{}.json.{}.tmp",
        sidecar.transfer_id,
        temp_suffix()
    ));
    let json =
        serde_json::to_vec(sidecar).map_err(|error| std::io::Error::other(error.to_string()))?;
    std::fs::write(&temp, json)?;
    if let Err(error) = std::fs::rename(&temp, &target) {
        let _ = std::fs::remove_file(&temp);
        return Err(error);
    }
    Ok(())
}

/// The partials folder under the canonical Receive Folder.
fn partials_dir(root: &Path) -> PathBuf {
    root.join(PARTIALS_DIR)
}

/// The Partial file for `transfer_id`: an internal name in the partials
/// folder, renamed to `final_name` in its destination folder when the Transfer
/// completes (112-b).
fn partial_path(root: &Path, transfer_id: &str) -> PathBuf {
    partials_dir(root).join(format!("{transfer_id}.part"))
}

/// Assigns the final name once (docs/host-api.md §6.3, §6.1): the requested
/// name when nothing in the destination folder carries it and no other Partial
/// in the same folder reserved it, otherwise the first free `stem (n)ext`.
/// The exact numbering beyond `(2)` and illegal-character substitution are #11.
fn assign_final_name(destination: &Path, requested: &str, reserved: &HashSet<String>) -> String {
    let existing = dir_names_lowercase(destination);
    let taken = |name: &str| {
        reserved.contains(&name.to_lowercase()) || existing.contains(&name.to_lowercase())
    };
    if !taken(requested) {
        return requested.to_string();
    }
    let (stem, extension) = split_extension(requested);
    for number in 2u32..u32::MAX {
        let candidate = format!("{stem} ({number}){extension}");
        if !taken(&candidate) {
            return candidate;
        }
    }
    unreachable!("an available (n) suffix always exists before u32::MAX");
}

/// Every entry name in `destination`, lowercased for Windows' case-insensitive
/// comparison. An unreadable folder contributes nothing: the assignment then
/// only guards against the sidecars' reserved names.
fn dir_names_lowercase(destination: &Path) -> HashSet<String> {
    std::fs::read_dir(destination)
        .map(|entries| {
            entries
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.file_name().to_string_lossy().to_lowercase())
                .collect()
        })
        .unwrap_or_default()
}

/// Splits a file name into its stem and its extension (`"archive.tar.gz"` →
/// `"archive.tar"` + `".gz"`). A leading dot is part of the name (`".gitignore"`
/// has no extension), matching how Windows treats it.
fn split_extension(name: &str) -> (String, String) {
    match name.rfind('.') {
        Some(position) if position > 0 => {
            (name[..position].to_string(), name[position..].to_string())
        }
        _ => (name.to_string(), String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn identity<'a>(
        device_id: &'a str,
        name: &'a str,
        source_path: Option<&'a str>,
        size: u64,
        modified_ms: u64,
        folder: &'a str,
    ) -> Identity<'a> {
        Identity {
            device_id,
            name,
            source_path,
            size,
            modified_ms,
            folder,
        }
    }

    #[test]
    fn plain_names_are_valid_and_separators_are_not() {
        assert!(valid_name("clip.mp4"));
        assert!(valid_name("a (2).txt"));
        assert!(!valid_name(""));
        assert!(!valid_name("."));
        assert!(!valid_name(".."));
        assert!(!valid_name("a/b"));
        assert!(!valid_name("a\\b"));
    }

    #[test]
    fn a_fresh_partial_then_its_resume_round_trips() {
        let root = tempfile::tempdir().expect("the receive folder should exist");
        let id = identity("dev_1", "clip.mp4", None, 10, 20, "");

        let opened = open(root.path(), &[], &id, 1000).expect("the open succeeds");
        assert!(opened.fresh);
        assert_eq!(opened.bytes, 0);
        assert_eq!(opened.final_name, "clip.mp4");
        assert_eq!(opened.folder, "");

        let found = find(root.path(), &[], &id)
            .expect("the query succeeds")
            .expect("the Partial matches");
        assert_eq!(found.transfer_id, opened.transfer_id);
        assert_eq!(found.final_name, "clip.mp4");
        assert_eq!(found.bytes, 0);

        // The resumed open answers the same identity.
        let resumed = open(root.path(), &[], &id, 2000).expect("the resume succeeds");
        assert!(!resumed.fresh);
        assert_eq!(resumed.transfer_id, opened.transfer_id);
        assert_eq!(resumed.created_ms, opened.created_ms, "the sidecar's time");
    }

    #[test]
    fn a_sidecar_missing_its_partial_file_is_not_a_match() {
        let root = tempfile::tempdir().expect("the receive folder should exist");
        let id = identity("dev_1", "clip.mp4", None, 10, 20, "");
        let opened = open(root.path(), &[], &id, 1000).expect("the open succeeds");
        let partial = partial_path(root.path(), &opened.transfer_id);
        std::fs::remove_file(&partial).expect("the Partial file should go");
        assert!(
            find(root.path(), &[], &id)
                .expect("the query succeeds")
                .is_none(),
            "a ghost sidecar is not a resumable Transfer"
        );
    }

    #[test]
    fn a_corrupt_sidecar_is_ignored_without_crashing() {
        let root = tempfile::tempdir().expect("the receive folder should exist");
        let id = identity("dev_1", "clip.mp4", None, 10, 20, "");
        let opened = open(root.path(), &[], &id, 1000).expect("the open succeeds");
        let sidecar_dir = partials_dir(root.path());
        let mut garbage = std::fs::read_dir(&sidecar_dir)
            .expect("the partials folder lists")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .find(|path| path.extension().map(|e| e == "json").unwrap_or(false))
            .expect("one sidecar file");
        garbage.set_extension("json.corrupt");
        std::fs::write(&garbage, "{ not json").expect("the corrupt file is written");

        // The corrupt file is not a sidecar; the healthy one still matches.
        let found = find(root.path(), &[], &id)
            .expect("the query succeeds")
            .expect("the Partial matches");
        assert_eq!(found.transfer_id, opened.transfer_id);
    }

    #[test]
    fn a_destination_folder_created_inside_the_root_stays_inside() {
        let root = tempfile::tempdir().expect("the receive folder should exist");
        let segments: Vec<String> = vec!["a".to_string(), "b".to_string()];
        let opened = open(
            root.path(),
            &segments,
            &identity("dev_1", "f.bin", None, 1, 2, "a/b"),
            1000,
        )
        .expect("the open succeeds");
        assert_eq!(opened.folder, "a/b");
        assert!(root.path().join("a").join("b").is_dir());
        // The partials folder is under the root and never in the destination.
        assert!(
            !root.path().join("a").join(".host-partials").exists(),
            "the partials folder lives at the root only"
        );
    }
}
