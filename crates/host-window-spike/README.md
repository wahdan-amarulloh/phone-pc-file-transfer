# host-window-spike

**Throwaway spike.** It answers one question for issue #2: can GPUI carry the
Host window on Windows? It is not production code and is not part of M1.

## Run it

```sh
cargo run -p host-window-spike
```

This opens a single Windows window with two panes. The left pane is the
Explorer as a Table with a header and four sample rows. The right pane is the
Drop target pane. The rows are deliberately misleading shapes — an unlocked
file, a locked one (Delete disabled in its row menu), and two plain ones — so
later slices can build actions against realistic data.

Drag a row from the Explorer onto the Drop target pane to see the drop
reported. Hovering a dragged row over the target highlights it.

Right-click a row to open its menu: Open and Rename carry icons, a separator
splits them from Delete and Send to Device, and a disabled item cannot be
chosen. Delete is disabled on the locked row; Send to Device is always disabled
because the spike has no Device. Choosing a command reports the command and the
file it ran on in the status line at the bottom of the window.

## Tests

The headless tests open the view, render frames, and assert the delegate
reports four rows, that a known row is present, that dragging a row onto the
Drop target pane reports the file and the destination while dropping it
elsewhere reports nothing, and that the row menu reports the chosen command's
file (and that choosing Delete on the locked row reports nothing):

```sh
cargo test -p host-window-spike
```

## Dependencies

The direct dependency `gpui-kit` is pinned to an exact version (`=0.13.0`), and
the GPUI crates it pulls in are pinned through the committed workspace
`Cargo.lock`. GPUI ships no semver promise, so a moving version could break the
window between runs.

## Removal plan

If the spike fails, this crate is deleted and the project switches to Tauri v2,
updating `docs/adr/0003-gpui-for-the-host-window.md`. Until the verdict slice
decides, nothing outside this crate depends on it.
