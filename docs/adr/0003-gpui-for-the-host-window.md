---
status: accepted
---
# GPUI for the Host window

The developer chose GPUI for the Host window over the Tauri v2 recommendation. As of November 2026, one project's notes say the `gpui` crate on crates.io is stale, apps outside Zed depend on a snapshot via `gpui-component` or on a git dependency on Zed, and Zed's crates carry no semver promise. The project therefore pins exact versions with a committed `Cargo.lock`.

## Considered Options

- **Tauri v2:** the recommended alternative (native menus, web UI, stable releases). Documented as the fallback should GPUI later prove unusable; the spike did not need it.
- **egui:** pure Rust, but custom-drawn menus and a less native look.

## Consequences

- The Host core stays free of any GPUI dependency, so the window can be replaced.
- A spike gates M1: a Windows window with a Table having per-row right-click menus, dragging between panes, dropping OS files onto the window, and progress bars.
- There is no tray icon; GPUI has no built-in tray support that was found, and the tray was dropped from scope.

## Spike outcome: pass

The spike (crate `host-window-spike`, issue #2) passed every criterion, so GPUI keeps its place and Tauri v2 is not adopted. Functional behaviour was verified on the running window by reading its accessibility tree and OCR of screen captures; what each check was and what still needs a human eye is recorded in the crate's README.

- The Table renders its header and four sample rows with the correct Name, Kind and Lock values (seen on the running window).
- Right-clicking a row opens a menu with Open, Rename, Delete and Send to Device (seen on the running window); the icons, the separator, and Delete disabled on the locked row are asserted by the spike's headless tests.
- Dragging a row onto the Drop target pane reports the file and the destination (report read off the running window); dropping elsewhere reports nothing (headless test).
- A Transfer started from the button drives the progress bar from "Ready" through "Transferring — N%" to "Transfer complete" with no further input (status read off the running window); the button greys out while it runs (headless test).
- Dropping Windows Explorer files on the window reports every path (proven through the platform file-drop pipeline in the headless test; a real Explorer drag is not automatable in this environment).

One layout hazard was found and fixed while recording the verdict: on the real window, a `DataTable` inside a flex column pushes its fixed-height footer siblings off the bottom of the window unless those siblings are `flex_shrink_0` and the flexible row can shrink (`min_h_0`). With that, the progress bar and status lines stay inside the window. The headless test window never reproduces the overflow, so no headless test can guard it; the fix was verified by running the window and reading the footer off it.

The spike crate is throwaway and is not part of M1; it is kept as a reference for the window work rather than deleted. GPUI crates still carry no semver promise, so exact versions stay pinned with a committed `Cargo.lock`.

