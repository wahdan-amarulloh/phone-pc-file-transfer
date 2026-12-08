# host-window-spike

**Throwaway spike.** It answers one question for issue #2: can GPUI carry the
Host window on Windows? It is not production code and is not part of M1.

## Run it

```sh
cargo run -p host-window-spike
```

This opens a single Windows window showing the Explorer pane as a Table with a
header and four sample rows. The rows are deliberately misleading shapes — an
unlocked file, a locked one (Delete will be disabled later), and two plain
ones — so later slices can build actions against realistic data.

## Tests

The headless test opens the view, renders a frame, and asserts the delegate
reports four rows and that a known row is present:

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
