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

/// `bg/surface` — card and pill surfaces (#1B1E24).
pub const SURFACE: u32 = 0x1B1E24FF;

/// `bg/raised` — the neutral StatusPill background (#232730).
pub const RAISED: u32 = 0x232730FF;

/// `bg/hover` — hover backgrounds (#2A2F3A).
pub const HOVER: u32 = 0x2A2F3AFF;

/// `bg/selected` — the selected NavItem background (#22344D).
pub const SELECTED: u32 = 0x22344DFF;

/// `text/secondary` — secondary text, URL fields and nav labels (#A3ABBB).
pub const TEXT_SECONDARY: u32 = 0xA3ABBBFF;

/// `accent/default` — the accent (#4DA3FF).
pub const ACCENT: u32 = 0x4DA3FFFF;

/// `text/on-accent` — text placed on an accent fill (#0B1220).
pub const TEXT_ON_ACCENT: u32 = 0x0B1220FF;

/// `success/default` — the Running pill text (#3DD68C).
pub const SUCCESS: u32 = 0x3DD68CFF;

/// `success/subtle` — the Running pill background (#14382A).
pub const SUCCESS_SUBTLE: u32 = 0x14382AFF;

/// `warning/default` — the plain-HTTP notice text (#F5B544).
pub const WARNING: u32 = 0xF5B544FF;

/// `warning/subtle` — the plain-HTTP notice background (#3B2F14).
pub const WARNING_SUBTLE: u32 = 0x3B2F14FF;

/// `danger/default` — an invalid port hint (#FF6B6B).
pub const DANGER: u32 = 0xFF6B6BFF;

/// `danger/subtle` — a danger surface (#3F1F24).
pub const DANGER_SUBTLE: u32 = 0x3F1F24FF;

/// The QR's light modules and quiet zone: `text/primary`, the lightest token,
/// so the code stays scannable against its dark modules.
pub const QR_LIGHT: u32 = TEXT_PRIMARY;

/// The QR's dark modules: `bg/sidebar`, the darkest token, for contrast.
pub const QR_DARK: u32 = SIDEBAR;

/// The dialogs' scrim (docs/design/README.md, "Approval dialog": "Modal over a
/// 60% scrim"): black at 60% opacity, so the shell stays visible behind the
/// dialog. Not a color token; the tokens file has no scrim variable, and the
/// opacity is the design's own hard value like the spacing and radii.
pub const SCRIM: u32 = 0x00000099;

/// The scrim's color as GPUI's `rgba`-style floats: `(red, green, blue, alpha)`
/// in 0.0–1.0, so a test can read the 60% opacity straight from the constant.
pub fn scrim_rgba() -> (f32, f32, f32, f32) {
    (
        ((SCRIM >> 24) & 0xFF) as f32 / 255.,
        ((SCRIM >> 16) & 0xFF) as f32 / 255.,
        ((SCRIM >> 8) & 0xFF) as f32 / 255.,
        (SCRIM & 0xFF) as f32 / 255.,
    )
}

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
        assert_eq!(SURFACE, opaque(token("bg/surface")));
        assert_eq!(RAISED, opaque(token("bg/raised")));
        assert_eq!(HOVER, opaque(token("bg/hover")));
        assert_eq!(SELECTED, opaque(token("bg/selected")));
        assert_eq!(TEXT_SECONDARY, opaque(token("text/secondary")));
        assert_eq!(ACCENT, opaque(token("accent/default")));
        assert_eq!(TEXT_ON_ACCENT, opaque(token("text/on-accent")));
        assert_eq!(SUCCESS, opaque(token("success/default")));
        assert_eq!(SUCCESS_SUBTLE, opaque(token("success/subtle")));
        assert_eq!(WARNING, opaque(token("warning/default")));
        assert_eq!(WARNING_SUBTLE, opaque(token("warning/subtle")));
        assert_eq!(DANGER, opaque(token("danger/default")));
        assert_eq!(DANGER_SUBTLE, opaque(token("danger/subtle")));
        assert_eq!(QR_LIGHT, opaque(token("text/primary")));
        assert_eq!(QR_DARK, opaque(token("bg/sidebar")));
    }

    /// The scrim is not a token, so nothing in the tokens file can contradict
    /// it; this pins the constant's own shape (black, 60% alpha) against
    /// accidental edits (issue #85).
    #[test]
    fn the_scrim_constant_carries_the_designs_60_percent() {
        let (red, green, blue, alpha) = scrim_rgba();
        assert_eq!((red, green, blue), (0., 0., 0.));
        assert!((alpha - 0.6).abs() < 1e-6, "alpha was {alpha}");
    }
}
