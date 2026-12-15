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
use std::io::{Seek, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::settings::temp_suffix;

/// The hidden folder under the Receive Folder that holds the Partials and
/// their sidecars. Host-internal: the contract never names it, it is never
/// listed or downloadable through `/api/list` or `/api/files`, and tests assert
/// observable behavior only.
pub(crate) const PARTIALS_DIR: &str = ".host-partials";

/// Whether `name` is the internal Partials folder's name (issue #113). The
/// store's name is Host-internal: it is never a client file name and never a
/// client-visible path component, on any platform. The comparison lowercases
/// with Unicode [`str::to_lowercase`], the same fold [`assign_final_name`] and
/// [`dir_names_lowercase`] use, and trims trailing dots and spaces the way
/// Windows names folders, so every spelling Windows folds onto the same folder
/// — `.HOST-PARTIALS`, `.host-partials.`, `.host-partials ` included — is
/// refused.
pub(crate) fn is_partials_dir_name(name: &str) -> bool {
    folded_partials_name(name) == PARTIALS_DIR
}

/// `name` lowercased with its trailing dots and spaces trimmed (issue #113):
/// the one fold every reserved-name comparison uses, so a name and the folder
/// Windows would create from it cannot disagree.
fn folded_partials_name(name: &str) -> String {
    name.to_lowercase().trim_end_matches(['.', ' ']).to_string()
}

/// Whether the canonical `path` lies inside the Partials store under the
/// canonical `root` (issue #113). The check runs on the canonical components,
/// not on the requested segments, so a symlink or junction whose own name is
/// not the reserved one but which resolves into the store is refused and
/// hidden too. The predicate matches *any* component with the reserved name
/// under the root — the store's own folder and, on a case-sensitive files
/// system, a user folder spelled `.HOST-PARTIALS` alike — so both are hidden
/// from the clients; unrelated dotfiles are unaffected.
pub(crate) fn is_inside_partials(root: &Path, path: &Path) -> bool {
    path.strip_prefix(root).is_ok_and(|relative| {
        relative
            .components()
            .any(|component| is_partials_dir_name(&component.as_os_str().to_string_lossy()))
    })
}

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
    /// 400 `invalid_path`: the destination names the Host's own Partials store
    /// (a well-formed step onto a Host-internal sink, not a client folder), or
    /// an existing component of it is a file rather than a folder.
    InvalidPath,
    /// 403 `outside_root`: a destination that resolves outside the Receive
    /// Folder, including through a link.
    OutsideRoot,
    /// 507 `storage_full`: the Receive Folder, a destination folder, the
    /// Partial file or the sidecar could not be created.
    Storage,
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
    // A folder that does not exist finds no match; one that is the Host's own
    // Partial store or a file, or that exists but escapes, is refused by
    // [`resolve`].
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
/// Receive Folder, refusing any existing component that resolves outside it, a
/// destination inside the Host's own Partials store, and a component that is a
/// file rather than a folder (all via [`resolve`]). A fresh open assigns
/// `final_name` once — never colliding with an existing file or folder, or
/// another Partial's final name in the same folder — creates the empty Partial
/// file and its sidecar, and mints the `transfer_id`. The caller serializes
/// calls, so two concurrent requests cannot both create one.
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
/// separator, not empty, not `.` or `..`, not the Host's own Partial store name
/// (its folder must never be assigned as a final name, issue #113), and no
/// Windows drive/root prefix (which `Path::join` would treat as absolute,
/// letting `C:evil.txt` escape the destination). Illegal Windows characters are
/// #11's substitution, not a refusal.
pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !is_partials_dir_name(name)
        && !crate::path_safety::has_windows_prefix(name)
}

/// Resolves the destination for `segments` under the canonical `root`.
///
/// Every existing component is canonicalized and must stay under the root, so a
/// symlink or junction cannot carry the destination out; a component that does
/// not exist ends the walk — the remaining segments are created by the caller
/// for a `create` request, or the destination simply does not exist for a
/// query. An existing component must be a folder: a file where a folder was
/// asked for is refused (`InvalidPath`), never written into. A destination
/// whose canonical path lies inside the Host's own Partials store is refused
/// too (`InvalidPath`), on the canonical path — so an alias (a link whose own
/// name is not the reserved one) is caught like the store itself — and any
/// case-insensitive spelling of the store's name as a segment is refused
/// before the walk starts, so a `create` cannot even make the store (issue
/// #113). `None` is "the destination does not exist"; `Ok(Some(..))` is its
/// canonical path.
fn resolve(
    root: &Path,
    segments: &[String],
    create: bool,
) -> Result<Option<PathBuf>, ReceiveError> {
    if segments.iter().any(|segment| is_partials_dir_name(segment)) {
        return Err(ReceiveError::InvalidPath);
    }
    let mut current = root.to_path_buf();
    for (index, segment) in segments.iter().enumerate() {
        current.push(segment);
        match std::fs::symlink_metadata(&current) {
            Ok(_) => {
                // The component exists (a link is metadata without following):
                // canonicalize it and refuse anything that lands outside, is a
                // file where a folder was asked for, or lands inside the
                // Host's own Partials store.
                let canonical =
                    dunce::canonicalize(&current).map_err(|_| ReceiveError::OutsideRoot)?;
                if !canonical.starts_with(root) {
                    return Err(ReceiveError::OutsideRoot);
                }
                if !canonical.is_dir() {
                    return Err(ReceiveError::InvalidPath);
                }
                if is_inside_partials(root, &canonical) {
                    return Err(ReceiveError::InvalidPath);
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
                // The requested segments were already folded, but Windows
                // normalizes the folder it actually creates (trailing dots and
                // spaces, a short name), so the same canonical check runs here:
                // a create must never hand back the Host's own Partial store
                // (issue #113).
                if is_inside_partials(root, &canonical) {
                    return Err(ReceiveError::InvalidPath);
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
/// crash; its file stays until the cleanup slice removes it. A sidecar whose
/// `bytes` fell behind its Partial (a crash between the file write and the
/// save) reads short, and opening the Partial truncates it back to the
/// recorded count (issue #114).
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
    let target = sidecar_path(root, &sidecar.transfer_id);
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

/// Removes the Partial of `transfer_id` and its sidecar from the canonical
/// Receive Folder (issue #115, docs/host-api.md §6.6).
///
/// The caller holds the per-run Partial mutation lock across this call, so a
/// `PUT` never appends into a Partial being deleted and a finalize never races
/// the removal: a cancel happens either before the finalize — the `PUT` then
/// finds the row closed — or after it, when there is nothing left to delete and
/// the finished file is untouched.
///
/// Nothing here can reach the finished file of a `done` Transfer: that file
/// carries its final name in the destination folder, never the Partial's
/// internal one. Returns whether anything was removed, so a call for an
/// already-removed identity is distinguishable; an already-absent file or
/// sidecar is not an error — the route still answers 204 when the other one
/// existed.
pub(crate) fn cancel(root: &Path, transfer_id: &str) -> Result<bool, ReceiveError> {
    let Ok(canonical_root) = dunce::canonicalize(root) else {
        // No Receive Folder, no Partial: nothing to remove.
        return Ok(false);
    };
    Ok(
        remove_if_present(&partial_path(&canonical_root, transfer_id))?
            | remove_if_present(&sidecar_path(&canonical_root, transfer_id))?,
    )
}

/// Removes `path` if it exists, reporting whether it did.
fn remove_if_present(path: &Path) -> Result<bool, ReceiveError> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(ReceiveError::Storage),
    }
}

/// The sidecar file for `transfer_id`: an internal name beside its Partial.
fn sidecar_path(root: &Path, transfer_id: &str) -> PathBuf {
    partials_dir(root).join(format!("{transfer_id}.json"))
}

/// An open Partial a `PUT /api/receive/{transfer_id}` is writing into
/// (issue #114, docs/host-api.md §6.4).
///
/// The writer owns the parsed sidecar and the Partial's file handle, positioned
/// at the byte count the sidecar records, so every append is both the on-disk
/// write and the durable count update: the sidecar is re-saved atomically after
/// each chunk, so a restart sees the bytes the Host already holds. The caller
/// owns the ordering — it writes, then reports the new count to the Transfer
/// row — so `bytes` never decreases.
pub(crate) struct PartialWriter {
    /// The canonical Receive Folder root the Partial and its sidecar live under.
    root: PathBuf,
    sidecar: Sidecar,
    file: std::fs::File,
}

impl PartialWriter {
    /// Opens the Partial `transfer_id` for appending, positioned at the held
    /// byte count, or `None` when no Partial with that id exists under `root`
    /// (an unknown id, or one that survived a restart but was never re-opened
    /// with `POST`). The file is truncated to the held count first, so the
    /// Partial is exactly the bytes the sidecar records.
    pub(crate) fn open(root: &Path, transfer_id: &str) -> Result<Option<Self>, ReceiveError> {
        let Ok(canonical_root) = dunce::canonicalize(root) else {
            return Ok(None);
        };
        let sidecar = load_sidecars(&canonical_root)
            .into_iter()
            .find(|sidecar| sidecar.transfer_id == transfer_id);
        let Some(sidecar) = sidecar else {
            return Ok(None);
        };
        let partial = partial_path(&canonical_root, transfer_id);
        if !partial.is_file() {
            return Ok(None);
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(&partial)
            .map_err(|_| ReceiveError::Storage)?;
        file.set_len(sidecar.bytes)
            .map_err(|_| ReceiveError::Storage)?;
        file.seek(std::io::SeekFrom::Start(sidecar.bytes))
            .map_err(|_| ReceiveError::Storage)?;
        Ok(Some(Self {
            root: canonical_root,
            sidecar,
            file,
        }))
    }

    /// The bytes the Host holds.
    pub(crate) fn bytes(&self) -> u64 {
        self.sidecar.bytes
    }

    /// The Transfer's declared size.
    pub(crate) fn size(&self) -> u64 {
        self.sidecar.size
    }

    /// Writes `chunk` at the held offset and persists the new held count
    /// atomically before returning it (docs/host-api.md §6.4). Nothing is
    /// buffered whole: the caller streams chunk by chunk.
    pub(crate) fn append(&mut self, chunk: &[u8]) -> Result<u64, ReceiveError> {
        self.file
            .write_all(chunk)
            .map_err(|_| ReceiveError::Storage)?;
        self.sidecar.bytes += chunk.len() as u64;
        save_sidecar(&self.root, &self.sidecar).map_err(|_| ReceiveError::Storage)?;
        Ok(self.sidecar.bytes)
    }

    /// Closes the Partial and renames it into place as its assigned final name
    /// in the recorded destination folder (docs/host-api.md §6.4), removing the
    /// sidecar. A name taken since it was assigned gets the first free
    /// `(n)` successor — the existing file is never overwritten — and the name
    /// the file actually landed under is returned so the caller can report it.
    ///
    /// The recorded folder is re-resolved through [`resolve`] first, so a
    /// component swapped for a link (or vanished, or turned into a file) since
    /// the `POST` cannot carry the finished file out of the Receive Folder or
    /// into the Host's own Partial store: a folder that no longer resolves
    /// inside the root is refused (`OutsideRoot` / `InvalidPath`), never
    /// followed (issue #114 review).
    ///
    /// The caller holds the per-run Partial mutation lock across this call, so
    /// a `POST` cannot open a second Partial while this one finalizes, and the
    /// finalize cannot race a resume (issue #113).
    pub(crate) fn finalize(self) -> Result<String, ReceiveError> {
        // Drop the handle before the rename, so Windows lets the name move.
        drop(self.file);
        let destination = Self::destination(&self.root, &self.sidecar.folder)?;
        std::fs::create_dir_all(&destination).map_err(|_| ReceiveError::Storage)?;
        let final_name = free_final_name(&destination, &self.sidecar.final_name);
        let target = destination.join(&final_name);
        std::fs::rename(partial_path(&self.root, &self.sidecar.transfer_id), &target)
            .map_err(|_| ReceiveError::Storage)?;
        remove_sidecar(&self.root, &self.sidecar.transfer_id)?;
        Ok(final_name)
    }

    /// The canonical destination folder for the sidecar's recorded folder: the
    /// segments re-resolved under the canonical Receive Folder root with the
    /// same canonicalizing walk [`resolve`] applies at `POST` time, so the
    /// finalize follows the real folders, never a link that escaped since
    /// (issue #114 review). `create` is `false`: the folder existed when the
    /// `POST` resolved it, and re-creating a now-different path would be the
    /// escape itself.
    fn destination(root: &Path, folder: &str) -> Result<PathBuf, ReceiveError> {
        let segments: Vec<String> = folder
            .split('/')
            .filter(|segment| !segment.is_empty())
            .map(|segment| segment.to_string())
            .collect();
        match resolve(root, &segments, false)? {
            Some(destination) => Ok(destination),
            None => Err(ReceiveError::InvalidPath),
        }
    }
}

/// The first name in `destination` that does not exist, starting from
/// `requested` and falling through the `(n)` successors — the same rule the
/// fresh assignment used, so a name taken since it was assigned never
/// overwrites anything (docs/host-api.md §6.4).
fn free_final_name(destination: &Path, requested: &str) -> String {
    assign_final_name(destination, requested, &HashSet::new())
}

/// Removes the sidecar of `transfer_id`; an already-absent sidecar is gone
/// either way.
fn remove_sidecar(root: &Path, transfer_id: &str) -> Result<(), ReceiveError> {
    match std::fs::remove_file(sidecar_path(root, transfer_id)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(ReceiveError::Storage),
    }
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
