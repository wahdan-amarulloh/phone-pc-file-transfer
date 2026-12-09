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

Drag files from Windows Explorer onto the window to see them accepted: the
window tints blue while a platform file drag hovers over it, and releasing
reports every dropped path at full length in the status line. The whole window
accepts the drop, so a file released over either pane is reported.

Right-click a row to open its menu: Open and Rename carry icons, a separator
splits them from Delete and Send to Device, and a disabled item cannot be
chosen. Delete is disabled on the locked row; Send to Device is always disabled
because the spike has no Device. Choosing a command reports the command and the
file it ran on in the status line at the bottom of the window.

The bottom strip is a Transfer progress bar. At rest it sits at zero and reads
"Ready". Click **Start Transfer** to run a task that advances the bar to
completion over about a second, with no further input; the status line reports
the running percentage and then "Transfer complete". While a Transfer runs the
button is disabled, so it cannot be started twice.

## Tests

The headless tests open the view, render frames, and assert the delegate
reports four rows, that a known row is present, that dragging a row onto the
Drop target pane reports the file and the destination while dropping it
elsewhere reports nothing, that the row menu reports the chosen command's
file (and that choosing Delete on the locked row reports nothing), that an
OS file drop onto the window reports every path in a multi-file drop verbatim
while a drag that leaves without a Submit reports nothing, and that a Transfer
exposes its progress bar to assistive technology, cannot be started twice while
running, holds a partial value mid-flight, and advances on its own to a reported
completion with the bar at 100%:

```sh
cargo test -p host-window-spike
```

## Dependencies

The direct dependency `gpui-kit` is pinned to an exact version (`=0.13.0`), and
the GPUI crates it pulls in are pinned through the committed workspace
`Cargo.lock`. GPUI ships no semver promise, so a moving version could break the
window between runs.

## GPUI Kit notes

Facts that cost registry excavation to learn. Read this before starting a
spike slice, so #32, #33 and #34 don't pay for them again. Every slice appends
the facts it dug out before it closes, or the next slice pays for them again.

- **Assets.** A real window must register the asset bundle before opening
  anything: `gpui_kit::application().with_assets(gpui_kit::assets::AllAssets).run(|cx| { gpui_kit::init(cx); ... })`.
  Without `AllAssets`, icons and the theme's embedded assets don't resolve.
  Headless tests need only `cx.update(gpui_kit::init)`.
- **Context-menu seam.** A row's right-click menu is built in
  `TableDelegate::context_menu(row_ix, menu, window, cx) -> PopupMenu`. Capture
  the table entity with `cx.entity()` before building items, then build each
  item with `PopupMenuItem::new(label).icon(IconName::..).disabled(..).danger().on_click(..)`;
  in the handler, record into the delegate with `table.update(cx, |table, cx| { table.delegate_mut()..; cx.notify(); })`
  and call `window.refresh()`. The row's own state decides per-item
  enablement, so a locked row can disable Delete while others keep it.
- **The `run_until_parked` + frame dance.** In a `#[gpui_kit::test]`, an
  input event (`window.right_click(..)`, `window.drag_to(..)`) only produces
  its UI (the popup menu) after `cx.run_until_parked()`. Every later read or
  interaction needs a fresh `window.render_frame(cx)` inside
  `cx.update_window(..)` first, then `window.find(..)` / `window.within("popup-menu")`.
- **OS file drop.** GPUI's platform turns a Windows Explorer drag into an
  internal drag carrying `ExternalPaths`, so the same `drag_over` / `on_drop`
  seam serves it: bind `.drag_over::<ExternalPaths>(..)` for the accept
  highlight and `.on_drop(cx.listener(|this, paths: &ExternalPaths, ..| ..))`
  to read `paths.paths()`. The drop fires only on a `Submit`; a drag that only
  `Entered` then `Exited` reports nothing. The budget hint is `FileDropEvent`
  with `Entered { position, paths }` / `Submit { position }` / `Exited` /
  `Ended`, each `.to_platform_input()`.
- **Test-support ids.** Rows are found as `("row", row_ix)` (the id set in
  `render_tr`); the drop target and menu carry the ids `"drop-target"` and
  `"popup-menu"`. Any element you want to find needs `.test_support()` on its
  div. Menu items are addressed by index inside the menu, and a separator
  occupies an index and is inert. The OS-drop zone is `"window-drop-zone"`;
  reporting it is covered by `SpikeWorkspace::last_os_drop()`.
- **Progress bar.** `gpui_kit::component::progress::Progress` is the styled bar:
  `.value(0..=100)` clamps, and the component hands assistive technology the
  `ProgressIndicator` role, the percentage as its numeric value, min 0, max 100,
  and the accessible name from `.accessibility_label(..)`. It is observable
  without extra marking (the underlying base element already registers
  `test_support`). A disabled flag only reads as `Some(true)` from
  `ElementSnapshot::disabled()`; `None` is absence, not evidence.
- **Code-driven updates.** A view that moves on its own needs
  `cx.spawn(async move |this, cx| { .. })`: inside, `this` is a
  `WeakEntity<Self>`, and `this.update(cx, |this, cx| ..)` returns a `Result`
  that is `Err` once the entity is released — `.unwrap_or(..)` ends the loop on
  teardown. Sleep with `cx.background_executor().timer(Duration).await`; in
  tests the same call drives the fake clock. A test then waits with
  `cx.wait_for(window, timeout, |window, cx| ..)` (`gpui_kit::test::TestAppContextExt`),
  which renders a frame, runs the predicate, advances the test clock 10 ms and
  repeats until the predicate passes or the timeout panics. Reading entity
  state inside the predicate needs only `entity.read(cx)`; the predicate
  receives `(&mut Window, &mut App)`.

## Manual checklist (verdict slice)

Check by hand before the GPUI verdict, alongside `docs/roadmap.md`'s manual
checklist:

- Drag files from Windows Explorer over the window: it tints blue (accept
  highlight) and releasing drops them.
- A multi-file drop reports the full path of every file, verbatim, in the
  `os-drop-report` status line.
- Click **Start Transfer**: the bar fills smoothly from 0 to 100% over about a
  second, the status line counts up and ends at "Transfer complete", and the
  button greys out for the whole run. Confirm the fill animates without stutter
  (the component eases each value change) and the bar reaches its full width.

## Removal plan

If the spike fails, this crate is deleted and the project switches to Tauri v2,
updating `docs/adr/0003-gpui-for-the-host-window.md`. Until the verdict slice
decides, nothing outside this crate depends on it.
