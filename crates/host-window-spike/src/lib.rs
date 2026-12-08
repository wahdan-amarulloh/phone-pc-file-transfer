//! Throwaway spike: prove GPUI can carry the Host window.
//!
//! The Explorer pane is a GPUI Component [`DataTable`] backed by a
//! [`TableDelegate`]. This crate exists only to answer whether the toolkit can
//! host a real Windows window; see `README.md` and `docs/roadmap.md`.

use gpui_kit::component::table::{Column, DataTable, TableDelegate, TableState};
use gpui_kit::{
    div, px, App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Window,
};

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
}
