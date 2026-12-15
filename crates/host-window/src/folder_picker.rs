//! The folder-picker seam (issue #80): the settings screens pick a folder on
//! the Host through this seam, so a headless test can inject a picker instead
//! of opening the native OS dialog.
//!
//! `pick_folder` returns the chosen folder as a path, or `None` when the user
//! cancels the dialog. The production picker (`NativeFolderPicker`, added with
//! the `rfd` dependency) opens the native dialog and is the default; tests
//! inject a closure or a stub, so no real dialog ever opens in `just check`.
//! The seam lives in `host-window` only: `host-core` stays free of window
//! toolkit and dialog dependencies (ADR 0003).
//!
//! Since issue #123 the picker is invoked off the UI thread: the screens take
//! it out of the `Shell`, run it on the GPUI background executor, and apply
//! the result on the UI thread through `this.update` — the native dialog's
//! modal message pump must never run inside a click handler, where the `App`
//! is mutably borrowed and the observation task's `this.update` panics. The
//! trait is therefore `Send`.

use std::path::PathBuf;

/// Picks a folder on the Host, reporting the chosen path or `None` when the
/// user cancels.
///
/// The trait is `Send` because the picker is handed to a background task
/// while it works (issue #123): the blocking native dialog must never run
/// inside a GPUI click handler, whose `App` borrow the dialog's message pump
/// re-enters.
pub trait FolderPicker: Send {
    /// Picks a folder and reports its path, or `None` if the user cancels.
    fn pick_folder(&self) -> Option<PathBuf>;
}

/// Any callable that reports a picked folder is a picker: tests inject a
/// closure (`move || Some(path)`) or a stub struct implementing the trait.
impl<T> FolderPicker for T
where
    T: Fn() -> Option<PathBuf> + Send + ?Sized,
{
    fn pick_folder(&self) -> Option<PathBuf> {
        (self)()
    }
}

/// The production picker: opens the native OS folder dialog and reports the
/// chosen folder, or `None` when the user cancels.
pub struct NativeFolderPicker;

impl FolderPicker for NativeFolderPicker {
    fn pick_folder(&self) -> Option<PathBuf> {
        rfd::FileDialog::new().pick_folder()
    }
}

/// The default picker for the screens: the native OS folder dialog, behind the
/// seam. Headless tests swap in a closure or stub instead, so no dialog opens
/// in `just check`.
pub fn default_folder_picker() -> Box<dyn FolderPicker> {
    Box::new(NativeFolderPicker)
}

/// How the `Shell` holds the picker: `Some` while a pick is allowed (the
/// picker sits with the shell), `None` while a pick runs on the background
/// task (issue #123) — a second click during an open dialog is then a no-op,
/// and the task puts the picker back through `this.update` when it applies.
pub type HeldFolderPicker = Option<Box<dyn FolderPicker>>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use tempfile::TempDir;

    /// An injected picker reports the picked folder: the headless test drives
    /// the seam with a closure and observes the returned path (issue #80), and
    /// no real dialog opens because the picker is injected.
    #[test]
    fn an_injected_picker_reports_the_picked_folder() {
        let picked = TempDir::new().expect("the temporary folder should exist");
        let expected = picked.path().to_path_buf();
        let picker: Box<dyn FolderPicker> = Box::new({
            let path = expected.clone();
            move || Some(path.clone())
        });
        assert_eq!(picker.pick_folder(), Some(expected));
    }

    /// A cancelled pick reports `None` through the same seam.
    #[test]
    fn a_cancelled_pick_reports_none() {
        let picker: Box<dyn FolderPicker> = Box::new(|| None);
        assert_eq!(picker.pick_folder(), None);
    }

    /// A stub struct, not a closure, also stands in for the dialog.
    struct StubFolderPicker(PathBuf);

    impl FolderPicker for StubFolderPicker {
        fn pick_folder(&self) -> Option<PathBuf> {
            Some(self.0.clone())
        }
    }

    #[test]
    fn a_stub_folder_picker_reports_its_path() {
        let stub = StubFolderPicker(PathBuf::from("/picked/folder"));
        let picker: Box<dyn FolderPicker> = Box::new(stub);
        assert_eq!(picker.pick_folder(), Some(PathBuf::from("/picked/folder")));
    }

    /// The production default satisfies the seam: the factory hands back a
    /// `FolderPicker` the screens can call, without the test opening the
    /// native dialog. The real dialog is exercised by the manual checklist
    /// when #81 first wires the picker into the UI (issue #80).
    #[test]
    fn the_default_picker_is_the_seam() {
        let _picker: Box<dyn FolderPicker> = default_folder_picker();
    }

    /// The picker crosses to the background task that opens the dialog, so
    /// the seam is `Send` (issue #123). A compile-time property: the boxed
    /// picker moves into a spawned thread.
    #[test]
    fn the_boxed_picker_is_send_so_it_can_run_off_the_ui_thread() {
        fn assert_send<T: Send>(_: &T) {}
        let picker: Box<dyn FolderPicker> = Box::new(|| None);
        assert_send(&picker);
        std::thread::spawn(move || picker.pick_folder())
            .join()
            .expect("the picker thread should finish");
    }
}
