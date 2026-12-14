//! Shared path safety for every Host route that turns a client-supplied path
//! into a filesystem path under a root (docs/host-api.md §1; docs/spec.md,
//! "Visibility and path safety").
//!
//! One rule for the list route (#90), and reused unchanged by the file route
//! (#87), the zip route (#62) and the Receive Folder routes: decode the
//! `/`-separated UTF-8 path, refuse malformed segments (`400 invalid_path`),
//! resolve it under the root with `dunce::canonicalize`, and refuse anything
//! that escapes the root (`403 outside_root`), including through a symlink or
//! junction. A path that does not exist is `404 not_found`.

use std::path::{Path, PathBuf};

/// Why a client-supplied path was refused. The network face maps each variant
/// to the contract's status and code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PathError {
    /// Bad percent-encoding, non-UTF-8 after decoding, or an empty, `.`, `..`,
    /// backslash-bearing or control-character-bearing segment (400
    /// `invalid_path`).
    InvalidPath,
    /// The path resolves outside the root, including through a symlink or
    /// junction, or cannot be resolved at all for a reason other than absence
    /// (403 `outside_root`).
    OutsideRoot,
    /// The path does not exist (404 `not_found`).
    NotFound,
}

/// A validated path resolved under a root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ResolvedPath {
    /// The canonical absolute path on disk.
    pub(crate) path: PathBuf,
    /// The normalized, decoded path to echo back, `/`-joined; empty at the root.
    pub(crate) normalized: String,
    /// The validated segments, root-relative.
    pub(crate) segments: Vec<String>,
}

/// Parses a percent-encoded, `/`-separated path into validated segments.
///
/// An empty path is the root and yields no segments. Any malformed
/// percent-encoding, non-UTF-8 decoded bytes, or empty, `.`, `..`, backslash or
/// control-character segment is [`PathError::InvalidPath`]. A segment may not
/// carry a Windows drive or UNC prefix either, so `PathBuf::push` can never
/// replace the root.
pub(crate) fn parse(raw: &str) -> Result<Vec<String>, PathError> {
    parse_decoded(&decode_percent(raw)?)
}

/// Parses an already-percent-decoded, `/`-separated path into validated
/// segments.
///
/// The Receive Folder's `POST /api/receive` body carries its `folder` as plain
/// JSON (docs/host-api.md §6.3), already decoded; the URL routes carry it
/// percent-encoded and go through [`parse`]. Both share this one segment rule:
/// an empty path is the root and yields no segments, and any empty, `.`, `..`,
/// backslash or control-character segment is [`PathError::InvalidPath`]. A
/// segment may not carry a Windows drive or UNC prefix either, so
/// `PathBuf::push` can never replace the root.
pub(crate) fn parse_decoded(decoded: &str) -> Result<Vec<String>, PathError> {
    if decoded.is_empty() {
        return Ok(Vec::new());
    }

    let mut segments = Vec::new();
    for segment in decoded.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains('\\')
            || segment.chars().any(char::is_control)
            || has_windows_prefix(segment)
        {
            return Err(PathError::InvalidPath);
        }
        segments.push(segment.to_string());
    }
    Ok(segments)
}

/// Resolves `raw` under `root`: parse, canonicalize, and verify containment.
///
/// The canonical result must start with `root`, which the control face stores
/// as a canonical absolute path, so a symlink or junction that resolves outside
/// is refused. A missing path is [`PathError::NotFound`]; any other resolution
/// failure is [`PathError::OutsideRoot`], because it may be a link out of the
/// root or an unreadable folder.
pub(crate) fn resolve_under(root: &Path, raw: &str) -> Result<ResolvedPath, PathError> {
    let segments = parse(raw)?;

    let mut candidate = root.to_path_buf();
    for segment in &segments {
        candidate.push(segment);
    }

    let canonical = dunce::canonicalize(&candidate).map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => PathError::NotFound,
        _ => PathError::OutsideRoot,
    })?;
    if !canonical.starts_with(root) {
        return Err(PathError::OutsideRoot);
    }

    Ok(ResolvedPath {
        path: canonical,
        normalized: segments.join("/"),
        segments,
    })
}

/// Whether `segment` carries a Windows drive prefix (`C:`, `C:foo`), which
/// `PathBuf::push` would use to replace the root instead of extending it.
///
/// Slashes and backslashes are already refused, so a drive prefix is the only
/// remaining way a segment could be absolute on Windows. Colons are illegal in
/// Windows filenames anyway, so refusing them keeps the rule simple. The
/// Receive Folder's requested file `name` shares this rule (issue #113), so a
/// name like `C:evil.txt` never escapes its destination.
pub(crate) fn has_windows_prefix(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Decodes percent-encoded bytes (`%XX`) into UTF-8, leaving every other byte
/// as it is. `+` is literal in a path, not a space. Bad hex or bytes that are
/// not UTF-8 after decoding are [`PathError::InvalidPath`].
///
/// Exposed to the network face for the resume query's non-path values (`name`,
/// `source_path`), so the one decoder handles every percent-encoded input
/// (issue #113).
pub(crate) fn decode_percent(input: &str) -> Result<String, PathError> {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = bytes
                .get(index + 1)
                .and_then(|byte| hex_value(*byte))
                .ok_or(PathError::InvalidPath)?;
            let low = bytes
                .get(index + 2)
                .and_then(|byte| hex_value(*byte))
                .ok_or(PathError::InvalidPath)?;
            decoded.push((high << 4) | low);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).map_err(|_| PathError::InvalidPath)
}

/// The value of one ASCII hex digit, or `None`.
fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
