---
status: accepted
---
# GPUI for the Host window, with Tauri v2 as the fallback

The developer chose GPUI for the Host window over the Tauri v2 recommendation. As of November 2026, one project's notes say the `gpui` crate on crates.io is stale, apps outside Zed depend on a snapshot via `gpui-component` or on a git dependency on Zed, and Zed's crates carry no semver promise. The project therefore pins exact versions with a committed `Cargo.lock`.

## Considered Options

- **Tauri v2:** the recommended alternative (native menus, web UI, stable releases). Kept as the fallback if the spike fails.
- **egui:** pure Rust, but custom-drawn menus and a less native look.

## Consequences

- The Host core stays free of any GPUI dependency, so the window can be replaced.
- A spike gates M1: a Windows window with a Table having per-row right-click menus, dragging between panes, dropping OS files onto the window, and progress bars.
- There is no tray icon; GPUI has no built-in tray support that was found, and the tray was dropped from scope.
