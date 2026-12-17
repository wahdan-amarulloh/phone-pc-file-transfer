//! The Host window's Transfer progress text (issue #131).
//!
//! One helper renders the progress line the Stop-confirm dialog lists and the
//! Transfers panel (#55) will reuse: a single file reads its bytes of its size
//! and its percentage, and a Folder Transfer counts its files and sums their
//! bytes. The text is counted from the observed rows — the Host's own byte
//! counts — never estimated.

use crate::snapshot::ObservedTransfer;

/// The progress text for one Transfer row or one Folder Transfer group
/// (issue #131).
///
/// One row reads `<bytes> of <size> (<pct>%)`; several rows that share a
/// `folder_transfer_id` read `<done> of <total> files <pct>%`, with the
/// percentage from the summed bytes over the summed sizes. No rows have no
/// text.
// A prefactor for the Stop-confirm dialog (#132) and the Transfers panel
// (#55); neither is wired yet, so the helper stays unused until they land.
#[allow(dead_code)]
pub(crate) fn progress_text(rows: &[ObservedTransfer]) -> String {
    match rows {
        [] => String::new(),
        [row] => format!(
            "{} of {} ({}%)",
            human_bytes(row.bytes),
            human_bytes(row.size),
            percent(row.bytes as u128, row.size as u128)
        ),
        rows => {
            let done = rows.iter().filter(|row| row.state == "done").count();
            let bytes: u128 = rows.iter().map(|row| row.bytes as u128).sum();
            let size: u128 = rows.iter().map(|row| row.size as u128).sum();
            format!("{done} of {} files {}%", rows.len(), percent(bytes, size))
        }
    }
}

/// The whole percentage of `bytes` over `size`, `0` when `size` is `0` (the
/// contract's streamed zip reports no total).
fn percent(bytes: u128, size: u128) -> u128 {
    bytes.saturating_mul(100).checked_div(size).unwrap_or(0)
}

/// A byte count a person reads, the same units the Web Client page uses
/// (`docs/design/web-client.md`): `B`, `KB`, `MB`, `GB`, `TB`, one decimal
/// place above bytes.
fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[0])
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::ObservedTransfer;

    /// One observed row with the fields the progress text reads.
    fn row(state: &'static str, bytes: u64, size: u64) -> ObservedTransfer {
        ObservedTransfer {
            transfer_id: format!("t_{bytes}_{size}"),
            name: "file.bin".to_string(),
            direction: "host_to_device",
            bytes,
            size,
            state,
            folder_transfer_id: Some("f_1".to_string()),
            device_name: "Pixel 6a".to_string(),
        }
    }

    /// Issue #131, criterion 4: a single file reads its bytes of its size and
    /// its percentage — `62%`-style text.
    #[test]
    fn a_single_file_reads_its_bytes_and_percentage() {
        assert_eq!(
            progress_text(&[row("running", 62, 100)]),
            "62 B of 100 B (62%)"
        );
    }

    /// Issue #131, criterion 4: a Folder Transfer line counts its files and
    /// byte-sums the group — `24 of 80 files 30%`.
    #[test]
    fn a_folder_transfer_counts_its_files_and_sums_their_bytes() {
        let mut rows = Vec::new();
        for _ in 0..24 {
            rows.push(row("done", 1, 1));
        }
        for _ in 0..56 {
            rows.push(row("running", 0, 1));
        }
        assert_eq!(progress_text(&rows), "24 of 80 files 30%");
    }

    /// A group with no rows has no progress text.
    #[test]
    fn no_rows_have_no_progress_text() {
        assert_eq!(progress_text(&[]), "");
    }

    /// A zero size (the contract's streamed zip) reads zero percent instead of
    /// dividing by zero.
    #[test]
    fn a_zero_size_reads_zero_percent() {
        assert_eq!(progress_text(&[row("running", 0, 0)]), "0 B of 0 B (0%)");
    }
}
