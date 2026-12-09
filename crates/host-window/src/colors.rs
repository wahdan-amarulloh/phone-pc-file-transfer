//! Colors from `docs/design/tokens.json` (the "Host UI" collection, Dark mode).
//!
//! The design has 20 color variables; only the ones the shell needs are
//! mirrored here. This is a small constant module, not a theme system: the
//! token file stays the source of truth, and the test below reads it back and
//! compares it against these constants.

/// `bg/window` — the window background (#14161A).
pub const WINDOW: u32 = 0x14161AFF;

/// `bg/sidebar` — the sidebar and the title-bar chrome (#101215).
pub const SIDEBAR: u32 = 0x101215FF;

/// `border/default` — the hairlines between shell regions (#2B303B).
pub const BORDER: u32 = 0x2B303BFF;

/// `text/primary` — the window title (#E7EAF0).
pub const TEXT_PRIMARY: u32 = 0xE7EAF0FF;

/// `text/muted` — the main-area placeholder (#7B8498).
pub const TEXT_MUTED: u32 = 0x7B8498FF;

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// Reads one color token out of `docs/design/tokens.json`, so the test's
    /// expected values come from the design file rather than from this module.
    fn token(name: &str) -> u32 {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let tokens_path = manifest_dir.join("../../docs/design/tokens.json");
        let tokens = std::fs::read_to_string(&tokens_path)
            .unwrap_or_else(|error| panic!("read {}: {error}", tokens_path.display()));

        let marker = format!("\"{name}\": \"#");
        let start = tokens
            .find(&marker)
            .unwrap_or_else(|| panic!("token {name:?} is missing from {}", tokens_path.display()))
            + marker.len();
        let end = tokens[start..]
            .find('"')
            .expect("a token value ends with a quote")
            + start;
        u32::from_str_radix(&tokens[start..end], 16)
            .unwrap_or_else(|error| panic!("parse token {name:?}: {error}"))
    }

    /// A design token is `#RRGGBB`; the constants carry `#RRGGBBFF`, because
    /// the colors are opaque.
    fn opaque(hex: u32) -> u32 {
        hex << 8 | 0xFF
    }

    #[test]
    fn shell_colors_match_the_design_tokens() {
        assert_eq!(WINDOW, opaque(token("bg/window")));
        assert_eq!(SIDEBAR, opaque(token("bg/sidebar")));
        assert_eq!(BORDER, opaque(token("border/default")));
        assert_eq!(TEXT_PRIMARY, opaque(token("text/primary")));
        assert_eq!(TEXT_MUTED, opaque(token("text/muted")));
    }
}
