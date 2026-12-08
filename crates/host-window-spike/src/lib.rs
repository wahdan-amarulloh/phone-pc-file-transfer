//! Throwaway spike: prove GPUI can carry the Host window.
//!
//! The Explorer pane is a GPUI Component [`DataTable`] backed by a
//! [`TableDelegate`]. This crate exists only to answer whether the toolkit can
//! host a real Windows window; see `README.md` and `docs/roadmap.md`.

use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableState};
use gpui_kit::{
    div, px, rgba, App, AppContext as _, Context, Div, Entity, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};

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

/// Lock state of a sample row. `Locked` rows will have Delete disabled once the
/// Explorer grows actions; the spike only proves the shape renders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    /// A plain file or folder with no lock shown.
    Plain,
    /// Explicitly unlocked; Delete will be available later.
    Unlocked,
    /// Locked; Delete will be disabled later.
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
}

impl ExplorerDelegate {
    /// Build the delegate over the sample rows.
    ///
    /// Deliberately misleading shapes: one unlocked file, one locked file
    /// (Delete will be disabled later), and two plain files.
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
        }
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
}

impl Render for ExplorerPane {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(DataTable::new(&self.table))
    }
}

/// The spike's window: the Explorer pane beside the Drop target pane, holding
/// the report of the last drop so a headless test can assert it.
pub struct SpikeWorkspace {
    explorer: Entity<ExplorerPane>,
    last_drop: Option<DropReport>,
}

impl SpikeWorkspace {
    /// Build the workspace, constructing its Explorer pane against the window.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let explorer = cx.new(|cx| ExplorerPane::new(window, cx));
        Self {
            explorer,
            last_drop: None,
        }
    }

    /// The report of the most recent drop, if any file has been dropped on the
    /// Drop target pane.
    pub fn last_drop(&self) -> Option<&DropReport> {
        self.last_drop.as_ref()
    }
}

impl Render for SpikeWorkspace {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let report = match &self.last_drop {
            Some(report) => format!("Dropped {} on the Drop target pane", report.file),
            None => "Nothing dropped yet".to_string(),
        };
        div()
            .flex()
            .size_full()
            .child(div().flex_1().h_full().child(self.explorer.clone()))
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
            )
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
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{base::Root, px, size, TestAppContext};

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
