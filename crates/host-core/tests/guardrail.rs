//! Guardrail for issue #37: `host-core` must never depend on a window toolkit.
//!
//! The Host window lives in a separate crate and drives the core through its
//! control face (ADR 0003, CLAUDE.md). This test reads `host-core`'s own
//! `Cargo.toml` and fails `just check` (which runs `cargo test`) if a production
//! dependency names a window toolkit. Dev-dependencies are exempt: they never
//! ship in the core, and the seam-1 harness needs an HTTP client in tests only.

use std::path::Path;

/// Crates that carry a window toolkit, a UI framework, or a toolkit's webview.
const WINDOW_TOOLKITS: &[&str] = &[
    "gpui",
    "gpui-kit",
    "gpui-component",
    "tauri",
    "wry",
    "tao",
    "winit",
    "muda",
    "gtk",
    "gtk4",
    "glib",
    "gdk4",
    "egui",
    "eframe",
    "iced",
    "slint",
    "dioxus",
    "fltk",
    "druid",
    "xilem",
    "floem",
    "makepad",
    "sycamore",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Section {
    Other,
    ProductionDependencies,
    DevDependencies,
}

/// Collects the dependency names under production `[dependencies]` tables,
/// including target-specific ones such as `[target.'cfg(windows)'.dependencies]`,
/// and ignores `[dev-dependencies]`, `[build-dependencies]` and the rest.
fn production_dependencies(manifest: &str) -> Vec<String> {
    let mut section = Section::Other;
    let mut dependencies = Vec::new();

    for line in manifest.lines() {
        let line = line.trim();

        if line.starts_with('[') {
            section = if line.contains("dev-dependencies") {
                Section::DevDependencies
            } else if line.ends_with("dependencies]") {
                Section::ProductionDependencies
            } else {
                Section::Other
            };
            continue;
        }

        if section != Section::ProductionDependencies || line.is_empty() || line.starts_with('#') {
            continue;
        }

        // A dependency line is `name = ...` or `name.workspace = true`.
        if let Some((name, _)) = line.split_once('=') {
            let name = name.trim();
            if !name.is_empty() {
                dependencies.push(name.to_string());
            }
        }
    }

    dependencies
}

#[test]
fn host_core_has_no_window_toolkit_dependency() {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let manifest = std::fs::read_to_string(&manifest_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", manifest_path.display()));

    let offenders: Vec<String> = production_dependencies(&manifest)
        .into_iter()
        .filter(|name| WINDOW_TOOLKITS.contains(&name.as_str()))
        .collect();

    assert!(
        offenders.is_empty(),
        "host-core must not depend on a window toolkit (ADR 0003); found in {}: {}. \
         Move UI code to the separate Host window crate.",
        manifest_path.display(),
        offenders.join(", ")
    );
}

#[test]
fn guardrail_reads_production_dependencies_only() {
    let manifest = r#"
[package]
name = "example"

[dependencies]
axum = "=0.8.9"
gpui = { version = "=0.13.0" }

[dev-dependencies]
reqwest = { version = "=0.12.24", features = ["cookies"] }
tempfile = "=3.27.0"

[target.'cfg(windows)'.dependencies]
winit = "=0.30.0"
"#;

    let dependencies = production_dependencies(manifest);
    assert_eq!(dependencies, vec!["axum", "gpui", "winit"]);

    for dev_only in ["reqwest", "tempfile"] {
        assert!(
            !dependencies.iter().any(|name| name == dev_only),
            "{dev_only} is dev-only and must not count as a production dependency"
        );
    }
}
