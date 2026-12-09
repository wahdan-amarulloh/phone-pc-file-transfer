//! Throwaway spike: prove GPUI can carry the Host window.
//!
//! The Explorer pane is a GPUI Component [`DataTable`] backed by a
//! [`TableDelegate`]. This crate exists only to answer whether the toolkit can
//! host a real Windows window; see `README.md` and `docs/roadmap.md`.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableState};
use gpui_kit::component::Disableable as _;
use gpui_kit::{
    div, px, rgba, App, AppContext as _, Context, Div, Entity, ExternalPaths,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use std::path::PathBuf;
use std::time::Duration;

/// The payload carried while a row is dragged. Names the file being moved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraggedFile {
    /// The file the drag started on.
    pub name: SharedString,
}

/// The pane a drop landed on. The spike has a single destination, the Drop
/// target pane on the right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropPane {
    /// The Drop target pane.
    Target,
}

/// The outcome of a drop: which file landed on which pane.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DropReport {
    /// The file that was dropped.
    pub file: SharedString,
    /// The pane that accepted it.
    pub target: DropPane,
}

/// The paths the operating system handed to the window when files were dropped
/// on it from outside the app, such as from Windows Explorer.
///
/// This is the OS-level drop path, distinct from the in-app drag a row starts.
/// Paths are kept as the platform delivered them, at full length, so the window
/// can report them verbatim.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OsFileDropReport {
    /// Every path in the drop, in the order the platform reported them.
    pub paths: Vec<PathBuf>,
}

/// How often the running transfer's task advances the bar.
const TRANSFER_TICK: Duration = Duration::from_millis(40);

/// How far the bar advances per tick, in percent. Twenty ticks carry it to 100.
const TRANSFER_STEP: f32 = 5.0;

/// The state of the spike's one Transfer: how far its bar has advanced, and
/// whether the task is still running or has finished.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TransferProgress {
    /// How far the bar has advanced, from 0 to 100.
    percent: f32,
    /// Whether the transfer's task is still advancing the bar.
    running: bool,
    /// Whether the transfer reached 100 and stopped.
    completed: bool,
}

impl TransferProgress {
    /// Build a state. Private so callers go through the named states below,
    /// which keep `running` and `completed` from drifting apart.
    fn new(percent: f32, running: bool, completed: bool) -> Self {
        Self {
            percent,
            running,
            completed,
        }
    }

    /// A Transfer at rest: an empty bar that has not started.
    fn idle() -> Self {
        Self::new(0., false, false)
    }

    /// How far the bar has advanced, from 0 to 100.
    pub fn percent(&self) -> f32 {
        self.percent
    }

    /// Whether the transfer's task is still advancing the bar.
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Whether the transfer reached 100 and stopped.
    pub fn is_completed(&self) -> bool {
        self.completed
    }

    /// The line the workspace reports for this state.
    fn status(&self) -> String {
        if self.completed {
            "Transfer complete".to_string()
        } else if self.running {
            format!("Transferring — {}%", self.percent.round() as u32)
        } else {
            "Ready".to_string()
        }
    }
}

/// The little card that follows the cursor while a row is dragged.
struct DragPreview {
    name: SharedString,
}

impl Render for DragPreview {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded_md()
            .bg(rgba(0x3b82f6cc))
            .child(self.name.clone())
    }
}

/// A command offered by the Explorer's row menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExplorerCommand {
    /// Open the file or folder.
    Open,
    /// Rename the file or folder.
    Rename,
    /// Delete the file or folder; disabled on a locked row.
    Delete,
    /// Send the file to the Device; always disabled because the spike has none.
    SendToDevice,
}

impl ExplorerCommand {
    /// The label the menu shows and the report line repeats.
    pub fn label(self) -> &'static str {
        match self {
            ExplorerCommand::Open => "Open",
            ExplorerCommand::Rename => "Rename",
            ExplorerCommand::Delete => "Delete",
            ExplorerCommand::SendToDevice => "Send to Device",
        }
    }

    /// The icon the row menu shows for this command.
    fn icon(self) -> IconName {
        match self {
            ExplorerCommand::Open => IconName::FolderOpen,
            ExplorerCommand::Rename => IconName::Pencil,
            ExplorerCommand::Delete => IconName::Trash,
            ExplorerCommand::SendToDevice => IconName::SendHorizontal,
        }
    }

    /// Whether this command is destructive, so the menu marks it as danger.
    fn is_destructive(self) -> bool {
        self == ExplorerCommand::Delete
    }

    /// Whether this command is available on a row with the given lock. Send to
    /// Device is never available: the spike has no Device.
    fn is_disabled(self, lock: Lock) -> bool {
        match self {
            ExplorerCommand::Open | ExplorerCommand::Rename => false,
            ExplorerCommand::Delete => lock == Lock::Locked,
            ExplorerCommand::SendToDevice => true,
        }
    }
}

/// The outcome of choosing a row-menu command: which command ran, on which file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandReport {
    /// The command that was chosen.
    pub command: ExplorerCommand,
    /// The file the command applied to.
    pub file: SharedString,
}

/// Lock state of a sample row. `Locked` rows have Delete disabled in the row
/// menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    /// A plain file or folder with no lock shown.
    Plain,
    /// Explicitly unlocked; Delete is available.
    Unlocked,
    /// Locked; Delete is disabled.
    Locked,
}

/// One row in the sample Explorer table.
pub struct ExplorerRow {
    pub name: &'static str,
    pub kind: &'static str,
    pub lock: Lock,
}

impl ExplorerRow {
    fn lock_label(&self) -> &'static str {
        match self.lock {
            Lock::Plain => "",
            Lock::Unlocked => "Unlocked",
            Lock::Locked => "Locked",
        }
    }
}

/// The delegate backing the Explorer table.
pub struct ExplorerDelegate {
    rows: Vec<ExplorerRow>,
    last_command: Option<CommandReport>,
}

impl ExplorerDelegate {
    /// Build the delegate over the sample rows.
    ///
    /// Deliberately misleading shapes: one unlocked file, one locked file
    /// (Delete disabled in the row menu), and two plain files.
    pub fn new() -> Self {
        Self {
            rows: vec![
                ExplorerRow {
                    name: "holiday-photo.jpg",
                    kind: "File",
                    lock: Lock::Plain,
                },
                ExplorerRow {
                    name: "notes.txt",
                    kind: "File",
                    lock: Lock::Unlocked,
                },
                ExplorerRow {
                    name: "system.dat",
                    kind: "File",
                    lock: Lock::Locked,
                },
                ExplorerRow {
                    name: "Shared Folder",
                    kind: "Folder",
                    lock: Lock::Plain,
                },
            ],
            last_command: None,
        }
    }

    /// The command most recently chosen from a row menu, if any.
    pub fn last_command(&self) -> Option<&CommandReport> {
        self.last_command.as_ref()
    }

    /// Record that `command` was chosen for `file`, so the window can report it.
    fn record_command(&mut self, command: ExplorerCommand, file: SharedString) {
        self.last_command = Some(CommandReport { command, file });
    }
}

impl Default for ExplorerDelegate {
    fn default() -> Self {
        Self::new()
    }
}

/// The Host's Explorer pane, rooted at the sample rows for this spike.
pub struct ExplorerPane {
    table: Entity<TableState<ExplorerDelegate>>,
}

impl ExplorerPane {
    /// Build the pane, constructing its table state against the window.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let table = cx.new(|cx| TableState::new(ExplorerDelegate::new(), window, cx));
        Self { table }
    }

    /// The table state, for tests and later slices.
    pub fn table(&self) -> &Entity<TableState<ExplorerDelegate>> {
        &self.table
    }

    /// The command most recently chosen from a row menu, if any.
    pub fn last_command(&self, cx: &App) -> Option<CommandReport> {
        self.table.read(cx).delegate().last_command().cloned()
    }
}

impl Render for ExplorerPane {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .min_h_0()
            .child(DataTable::new(&self.table))
    }
}

/// The spike's window: the Explorer pane beside the Drop target pane. The Drop
/// target pane reports the last drop; a status line along the bottom reports
/// the last row-menu command, so a headless test can assert either.
pub struct SpikeWorkspace {
    explorer: Entity<ExplorerPane>,
    last_drop: Option<DropReport>,
    last_os_drop: Option<OsFileDropReport>,
    transfer: TransferProgress,
}

impl SpikeWorkspace {
    /// Build the workspace, constructing its Explorer pane against the window.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let explorer = cx.new(|cx| ExplorerPane::new(window, cx));
        Self {
            explorer,
            last_drop: None,
            last_os_drop: None,
            transfer: TransferProgress::idle(),
        }
    }

    /// The report of the most recent drop, if any file has been dropped on the
    /// Drop target pane.
    pub fn last_drop(&self) -> Option<&DropReport> {
        self.last_drop.as_ref()
    }

    /// The paths reported by the most recent OS file drop, if any files have
    /// been dragged onto the window from outside the app.
    pub fn last_os_drop(&self) -> Option<&OsFileDropReport> {
        self.last_os_drop.as_ref()
    }

    /// The command most recently chosen from a row menu, if any.
    pub fn last_command(&self, cx: &App) -> Option<CommandReport> {
        self.explorer.read(cx).last_command(cx)
    }

    /// The state of the spike's one Transfer: its bar's percentage and whether
    /// the task is running or has completed.
    pub fn transfer(&self) -> TransferProgress {
        self.transfer
    }

    /// Start a Transfer: a task that advances the bar to completion over time,
    /// without further input. Returns `false`, with no effect, while one runs.
    pub fn start_transfer(&mut self, cx: &mut Context<Self>) -> bool {
        if self.transfer.is_running() {
            return false;
        }
        self.transfer = TransferProgress::new(0., true, false);
        cx.notify();
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(TRANSFER_TICK).await;
            let running = this
                .update(cx, |this, cx| this.advance_transfer(cx))
                .unwrap_or(false);
            if !running {
                break;
            }
        })
        .detach();
        true
    }

    /// Advance the running Transfer by one step and report whether it still
    /// runs. A completed step moves the Transfer to 100 and stops the task.
    fn advance_transfer(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.transfer.is_running() {
            return false;
        }
        let percent = (self.transfer.percent() + TRANSFER_STEP).min(100.);
        let completed = percent >= 100.;
        self.transfer = TransferProgress::new(percent, !completed, completed);
        cx.notify();
        self.transfer.is_running()
    }
}

impl Render for SpikeWorkspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let report = match &self.last_drop {
            Some(report) => format!("Dropped {} on the Drop target pane", report.file),
            None => "Nothing dropped yet".to_string(),
        };
        let command = match self.last_command(cx) {
            Some(report) => format!("{} {}", report.command.label(), report.file),
            None => "No command chosen yet".to_string(),
        };
        let os_drop = match &self.last_os_drop {
            Some(report) => report
                .paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join("\n"),
            None => "Nothing dropped from Explorer yet".to_string(),
        };
        div()
            .id("window-drop-zone")
            .flex()
            .flex_col()
            .size_full()
            .drag_over::<ExternalPaths>(|style, _, _, _| style.bg(rgba(0x3b82f622)))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.last_os_drop = Some(OsFileDropReport {
                    paths: paths.paths().to_vec(),
                });
                cx.notify();
            }))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(div().flex_1().min_h_0().child(self.explorer.clone()))
                    .child(
                        div()
                            .id("drop-target")
                            .w(px(320.))
                            .h_full()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .border_l_1()
                            .border_color(rgba(0xffffff22))
                            .drag_over::<DraggedFile>(|style, _, _, _| {
                                style.bg(rgba(0x3b82f633)).border_color(rgba(0x3b82f6cc))
                            })
                            .on_drop(cx.listener(|this, file: &DraggedFile, _window, cx| {
                                this.last_drop = Some(DropReport {
                                    file: file.name.clone(),
                                    target: DropPane::Target,
                                });
                                cx.notify();
                            }))
                            .test_support()
                            .child("Drop target pane")
                            .child(report),
                    ),
            )
            .child(
                div()
                    .id("command-report")
                    .w_full()
                    .h(px(32.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .px(px(8.))
                    .border_t_1()
                    .border_color(rgba(0xffffff22))
                    .test_support()
                    .child(command),
            )
            .child(
                div()
                    .id("os-drop-report")
                    .w_full()
                    .h(px(48.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .px(px(8.))
                    .border_t_1()
                    .border_color(rgba(0xffffff22))
                    .test_support()
                    .child(os_drop),
            )
            .child(
                div()
                    .id("transfer-section")
                    .w_full()
                    .h(px(64.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(8.))
                    .border_t_1()
                    .border_color(rgba(0xffffff22))
                    .child(
                        Button::new("start-transfer")
                            .label("Start Transfer")
                            .disabled(self.transfer.is_running())
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.start_transfer(cx);
                            })),
                    )
                    .child(
                        Progress::new("transfer-progress")
                            .value(self.transfer.percent())
                            .accessibility_label("Transfer progress")
                            .w(px(240.)),
                    )
                    .child(
                        div()
                            .id("transfer-status")
                            .test_support()
                            .aria_label(self.transfer.status())
                            .child(self.transfer.status()),
                    ),
            )
    }
}

/// One row-menu item: the command's label and icon, and a handler that records
/// the command against `file`. `disabled` items cannot be chosen.
fn command_item(
    table: &Entity<TableState<ExplorerDelegate>>,
    command: ExplorerCommand,
    file: &SharedString,
    disabled: bool,
) -> PopupMenuItem {
    let table = table.clone();
    let file = file.clone();
    let item = PopupMenuItem::new(command.label())
        .icon(command.icon())
        .disabled(disabled)
        .on_click(move |_, window, cx| {
            table.update(cx, |table, cx| {
                table.delegate_mut().record_command(command, file.clone());
                cx.notify();
            });
            window.refresh();
        });
    if command.is_destructive() {
        item.danger()
    } else {
        item
    }
}

impl TableDelegate for ExplorerDelegate {
    fn columns_count(&self, _: &App) -> usize {
        3
    }

    fn rows_count(&self, _: &App) -> usize {
        self.rows.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        match col_ix {
            0 => Column::new("name", "Name").width(px(260.)),
            1 => Column::new("kind", "Kind").width(px(120.)),
            _ => Column::new("lock", "Lock").width(px(120.)),
        }
    }

    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        _window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(row) = self.rows.get(row_ix) else {
            return menu;
        };
        let file = SharedString::from(row.name);
        let lock = row.lock;
        let table = cx.entity();
        let item = |command: ExplorerCommand| {
            command_item(&table, command, &file, command.is_disabled(lock))
        };
        menu.item(item(ExplorerCommand::Open))
            .item(item(ExplorerCommand::Rename))
            .separator()
            .item(item(ExplorerCommand::Delete))
            .item(item(ExplorerCommand::SendToDevice))
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let Some(row) = self.rows.get(row_ix) else {
            return div();
        };
        let text = match col_ix {
            0 => row.name,
            1 => row.kind,
            _ => row.lock_label(),
        };
        div().child(SharedString::from(text))
    }

    fn cell_text(&self, row_ix: usize, col_ix: usize, _: &App) -> String {
        let Some(row) = self.rows.get(row_ix) else {
            return String::new();
        };
        match col_ix {
            0 => row.name.to_string(),
            1 => row.kind.to_string(),
            _ => row.lock_label().to_string(),
        }
    }

    fn render_tr(
        &mut self,
        row_ix: usize,
        _window: &mut Window,
        _cx: &mut Context<TableState<Self>>,
    ) -> Stateful<Div> {
        let mut row = div().id(("row", row_ix));
        if let Some(explorer_row) = self.rows.get(row_ix) {
            row = row.on_drag(
                DraggedFile {
                    name: SharedString::from(explorer_row.name),
                },
                |file: &DraggedFile, _offset, _window, cx| {
                    cx.new(|_| DragPreview {
                        name: file.name.clone(),
                    })
                },
            );
        }
        row
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::{TestAppContextExt as _, TestWindowExt as _};
    use gpui_kit::{
        base::Root, point, px, size, ExternalPaths, FileDropEvent, InputEvent as _, TestAppContext,
    };
    use std::path::PathBuf;
    use std::time::Duration;

    #[gpui_kit::test]
    fn explorer_table_reports_the_sample_rows(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let mut pane = None;
        let build = |window: &mut Window, cx: &mut Context<Root>| {
            let view = cx.new(|cx| ExplorerPane::new(window, cx));
            pane = Some(view.clone());
            Root::new(view, window, cx)
        };
        let window = cx.open_window(size(px(640.), px(420.)), build);
        let pane = pane.expect("the window ran its builder");

        cx.update_window(window.into(), |_, window, cx| {
            window.render_frame(cx);

            pane.update(cx, |pane, cx| {
                pane.table().update(cx, |table, cx| {
                    let delegate = table.delegate();
                    assert_eq!(
                        delegate.rows_count(cx),
                        4,
                        "the Explorer shows four sample rows"
                    );

                    let (headers, rows) = table.dump(cx);
                    assert_eq!(headers, ["Name", "Kind", "Lock"]);
                    assert!(
                        rows.iter().any(|row| row[0] == "system.dat"),
                        "the locked sample row is present"
                    );
                });
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn dragging_a_row_onto_the_target_pane_reports_the_file_and_destination(
        cx: &mut TestAppContext,
    ) {
        cx.update(gpui_kit::init);

        let (window, workspace) = open_workspace(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.drag_to(("row", 0usize), "drop-target", cx);

            workspace.update(cx, |workspace, _| {
                let report = workspace
                    .last_drop()
                    .expect("dropping on the target pane reports the file");
                assert_eq!(report.file.as_ref(), "holiday-photo.jpg");
                assert_eq!(report.target, DropPane::Target);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn dropping_a_row_outside_the_target_pane_reports_nothing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let (window, workspace) = open_workspace(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.drag_to(("row", 0usize), ("row", 2usize), cx);

            workspace.update(cx, |workspace, _| {
                assert!(
                    workspace.last_drop().is_none(),
                    "a drop off the target pane must report nothing"
                );
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn choosing_delete_on_an_unlocked_row_reports_the_file(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let (window, workspace) = open_workspace(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.right_click(("row", 1usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let row = window.find(("row", 1usize)).bounds();
            let menu = window.find("popup-menu").bounds();
            assert!(
                row.contains(&menu.origin),
                "the menu opens anchored to the row it was opened on"
            );
            let menu = window.within("popup-menu");
            assert_eq!(menu.find(2usize).role(), None, "the menu has a separator");
            assert_eq!(
                menu.find(2usize).disabled(),
                Some(true),
                "the separator is inert"
            );
            assert_ne!(
                menu.find(3usize).disabled(),
                Some(true),
                "Delete is enabled on an unlocked row"
            );
            assert_eq!(
                menu.find(4usize).disabled(),
                Some(true),
                "Send to Device is always disabled"
            );
            window.within("popup-menu").click(3usize, cx);
        })
        .unwrap();

        workspace.update(cx, |workspace, cx| {
            let report = workspace
                .last_command(cx)
                .expect("choosing Delete on the unlocked row reports the file");
            assert_eq!(report.command, ExplorerCommand::Delete);
            assert_eq!(report.file.as_ref(), "notes.txt");
        });
    }

    #[gpui_kit::test]
    fn choosing_delete_on_the_locked_row_does_nothing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let (window, workspace) = open_workspace(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.right_click(("row", 2usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let menu = window.within("popup-menu");
            assert_eq!(
                menu.find(3usize).disabled(),
                Some(true),
                "Delete is disabled on the locked row"
            );
            window.within("popup-menu").click(0usize, cx);
        })
        .unwrap();

        workspace.update(cx, |workspace, cx| {
            let report = workspace
                .last_command(cx)
                .expect("choosing Open on the locked row reports the file");
            assert_eq!(report.command, ExplorerCommand::Open);
            assert_eq!(report.file.as_ref(), "system.dat");
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.right_click(("row", 2usize), cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let menu = window.within("popup-menu");
            assert_eq!(
                menu.find(3usize).disabled(),
                Some(true),
                "Delete is disabled on the locked row"
            );
            window.within("popup-menu").click(3usize, cx);
        })
        .unwrap();

        workspace.update(cx, |workspace, cx| {
            let report = workspace
                .last_command(cx)
                .expect("the earlier Open report is still the last command");
            assert_eq!(
                report.command,
                ExplorerCommand::Open,
                "choosing the disabled Delete does nothing"
            );
            assert_eq!(report.file.as_ref(), "system.dat");
        });
    }

    #[gpui_kit::test]
    fn dropping_explorer_files_on_the_window_reports_every_path(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let (window, workspace) = open_workspace(cx);

        let first = PathBuf::from(r"C:\Users\me\Pictures\holiday photo.jpg");
        let second = PathBuf::from(r"D:\Shared Folder\report final.pdf");

        cx.update_window(window, |_, window, cx| {
            dispatch_os_file_drop(window, cx, vec![first.clone(), second.clone()], true);
        })
        .unwrap();

        workspace.update(cx, |workspace, _| {
            let report = workspace
                .last_os_drop()
                .expect("dropping Explorer files on the window reports their paths");
            assert_eq!(
                report.paths,
                vec![first, second],
                "every path in a multi-file drop is reported verbatim"
            );
        });
    }

    #[gpui_kit::test]
    fn dropping_files_outside_a_submit_reports_nothing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let (window, workspace) = open_workspace(cx);

        cx.update_window(window, |_, window, cx| {
            dispatch_os_file_drop(window, cx, vec![PathBuf::from(r"C:\t\touched.txt")], false);
        })
        .unwrap();

        workspace.update(cx, |workspace, _| {
            assert!(
                workspace.last_os_drop().is_none(),
                "a drag that leaves the window without a Submit must report no drop"
            );
        });
    }

    #[gpui_kit::test]
    async fn starting_a_transfer_advances_the_bar_to_completion(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let (window, workspace) = open_workspace(cx);

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            let bar = window.find("transfer-progress");
            assert_eq!(
                bar.role(),
                Some(gpui_kit::Role::ProgressIndicator),
                "the progress bar exposes the progress indicator role"
            );
            assert_eq!(
                bar.label(),
                Some("Transfer progress"),
                "the progress bar carries an accessible name"
            );
            assert!(bar.visible(), "the progress bar is rendered at rest");
        })
        .unwrap();

        workspace.update(cx, |workspace, _| {
            let transfer = workspace.transfer();
            assert_eq!(transfer.percent(), 0.0, "the bar rests at zero");
            assert!(!transfer.is_running(), "nothing is running at rest");
            assert!(!transfer.is_completed(), "nothing is complete at rest");
        });

        workspace.update(cx, |workspace, cx| {
            assert!(workspace.start_transfer(cx), "an idle transfer starts");
            assert!(
                !workspace.start_transfer(cx),
                "a running transfer cannot be started again"
            );
            assert!(workspace.transfer().is_running(), "the transfer is running");
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("start-transfer").disabled(),
                Some(true),
                "the Start button is disabled while a transfer runs"
            );
        })
        .unwrap();

        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            workspace.read(cx).transfer().is_completed()
        })
        .await;

        workspace.update(cx, |workspace, _| {
            let transfer = workspace.transfer();
            assert!(transfer.is_completed(), "completion is reported");
            assert_eq!(transfer.percent(), 100.0, "the bar reaches its final value");
            assert!(!transfer.is_running(), "the transfer stopped");
        });

        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("transfer-status").label(),
                Some("Transfer complete"),
                "the UI reports completion"
            );
        })
        .unwrap();
    }

    #[gpui_kit::test]
    async fn a_running_transfer_shows_partial_progress_before_completing(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);

        let (window, workspace) = open_workspace(cx);

        workspace.update(cx, |workspace, cx| {
            assert!(workspace.start_transfer(cx));
        });

        cx.wait_for(window, Duration::from_secs(5), |_, cx| {
            let percent = workspace.read(cx).transfer().percent();
            percent > 0. && percent < 100.
        })
        .await;

        let percent = workspace.update(cx, |workspace, _| {
            let transfer = workspace.transfer();
            assert!(
                transfer.percent() > 0. && transfer.percent() < 100.,
                "mid-flight the bar holds a partial value, not {}",
                transfer.percent()
            );
            assert!(
                transfer.is_running(),
                "the transfer is still running mid-flight"
            );
            assert!(!transfer.is_completed());
            transfer.percent()
        });

        // The status line's accessible label carries the running percentage,
        // so assistive technology can read it and a headless test can assert it.
        let expected = format!("Transferring — {}%", percent.round() as u32);
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(
                window.find("transfer-status").label(),
                Some(expected.as_str()),
                "the running percentage is exposed to assistive technology"
            );
        })
        .unwrap();
    }

    /// Drives the platform file-drop pipeline headlessly: Entered at a position
    /// inside the window, then either a Submit (released) or an Exited (left
    /// without dropping). `paths` is handed over the way Explorer hands them.
    fn dispatch_os_file_drop(window: &mut Window, cx: &mut App, paths: Vec<PathBuf>, submit: bool) {
        window.render_frame(cx);
        let position = point(px(120.), px(120.));
        window.dispatch_event(
            FileDropEvent::Entered {
                position,
                paths: ExternalPaths(paths.into()),
            }
            .to_platform_input(),
            cx,
        );
        window.render_frame(cx);
        if submit {
            window.dispatch_event(FileDropEvent::Submit { position }.to_platform_input(), cx);
        }
        window.dispatch_event(FileDropEvent::Exited.to_platform_input(), cx);
        window.dispatch_event(FileDropEvent::Ended.to_platform_input(), cx);
    }

    /// Opens the spike's two-pane workspace and returns its window and entity.
    fn open_workspace(
        cx: &mut TestAppContext,
    ) -> (gpui_kit::AnyWindowHandle, Entity<SpikeWorkspace>) {
        let mut workspace = None;
        let build = |window: &mut Window, cx: &mut Context<Root>| {
            let view = cx.new(|cx| SpikeWorkspace::new(window, cx));
            workspace = Some(view.clone());
            Root::new(view, window, cx)
        };
        let window = cx.open_window(size(px(900.), px(600.)), build);
        let workspace = workspace.expect("the window ran its builder");
        (window.into(), workspace)
    }
}
