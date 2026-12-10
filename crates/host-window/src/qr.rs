//! The Connection screen's scannable QR code.
//!
//! The URL is encoded with the pure-Rust `qrcode` crate and its module matrix
//! is painted as a small grid on the QR card. The quiet zone around the modules
//! is part of the drawing, so a phone camera can find the code's edges. The
//! payload is kept beside the matrix so a headless test can compare what the
//! card drew against a freshly encoded URL without a decoder.

use gpui_kit::{canvas, fill, point, px, rgba, size, Bounds, IntoElement, Styled as _};
use qrcode::{Color, QrCode};

use crate::colors;

/// The quiet zone around the modules, in modules: four light modules on every
/// side, the spec's minimum for a scannable code.
pub const QUIET_ZONE: usize = 4;

/// The QR card's drawing area, in pixels: the square the QR and its quiet zone
/// are painted into (docs/design/README.md, "Connection").
pub const AREA_SIZE: f32 = 264.;

/// The QR's module matrix plus the payload it encodes.
///
/// `payload` is the exact text encoded, kept beside the matrix so the headless
/// test can assert the card encoded the URL it showed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrEncoding {
    payload: String,
    /// The module matrix, row-major: `true` is a dark module.
    modules: Vec<bool>,
    /// Modules per side, not counting the quiet zone.
    width: usize,
}

impl QrEncoding {
    /// Encodes `payload`, or `None` when it does not fit a QR code.
    pub fn encode(payload: &str) -> Option<Self> {
        let code = QrCode::new(payload.as_bytes()).ok()?;
        let width = code.width();
        let modules = code
            .to_colors()
            .into_iter()
            .map(|color| color == Color::Dark)
            .collect();
        Some(Self {
            payload: payload.to_string(),
            modules,
            width,
        })
    }

    /// The exact text the matrix encodes.
    pub fn payload(&self) -> &str {
        &self.payload
    }

    /// Modules per side, not counting the quiet zone.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Whether the module at column `x`, row `y` is dark.
    ///
    /// Panics if the coordinate is outside the matrix.
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        assert!(
            x < self.width && y < self.width,
            "module outside the matrix"
        );
        self.modules[y * self.width + x]
    }

    /// The side of the drawn code including its quiet zone, in modules.
    pub fn quiet_side(&self) -> usize {
        self.width + QUIET_ZONE * 2
    }
}

/// The QR as a square element: dark modules on a light quiet zone, painted at
/// integer module sizes so every module lands on crisp pixel edges.
pub(crate) fn square(encoding: QrEncoding) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            let quiet_side = encoding.quiet_side() as f32;
            // An integer module size keeps modules crisp; the drawn square is
            // centered in the card's area.
            let module = (bounds.size.width.as_f32() / quiet_side).floor().max(1.);
            let drawn = module * quiet_side;
            let offset = ((bounds.size.width.as_f32() - drawn) / 2.).max(0.);
            (encoding, module, offset)
        },
        |bounds, (encoding, module, offset), window, _| {
            let origin_x = bounds.origin.x.as_f32() + offset;
            let origin_y = bounds.origin.y.as_f32() + offset;
            let side = module * encoding.quiet_side() as f32;
            // The light square carries the quiet zone as its margin.
            window.paint_quad(fill(
                Bounds::new(point(px(origin_x), px(origin_y)), size(px(side), px(side))),
                rgba(colors::QR_LIGHT),
            ));
            for y in 0..encoding.width() {
                for x in 0..encoding.width() {
                    if encoding.is_dark(x, y) {
                        let module_x = origin_x + module * (x + QUIET_ZONE) as f32;
                        let module_y = origin_y + module * (y + QUIET_ZONE) as f32;
                        window.paint_quad(fill(
                            Bounds::new(
                                point(px(module_x), px(module_y)),
                                size(px(module), px(module)),
                            ),
                            rgba(colors::QR_DARK),
                        ));
                    }
                }
            }
        },
    )
    .size(px(AREA_SIZE))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding_keeps_the_payload_and_yields_a_non_trivial_matrix() {
        let payload = "http://192.168.1.5:45152";
        let encoding = QrEncoding::encode(payload).expect("a short URL fits a QR code");

        assert_eq!(encoding.payload(), payload, "the payload round-trips");
        assert!(
            (21..=177).contains(&encoding.width()),
            "the matrix is a plausible QR size, got {}",
            encoding.width()
        );
        let mut dark = 0;
        for y in 0..encoding.width() {
            for x in 0..encoding.width() {
                if encoding.is_dark(x, y) {
                    dark += 1;
                }
            }
        }
        assert!(dark > 0, "a QR has dark modules");
        assert!(
            dark < encoding.width() * encoding.width(),
            "a QR has light modules too"
        );
    }

    #[test]
    fn encoding_is_deterministic_for_the_same_payload() {
        let payload = "http://10.0.0.2:45152";
        assert_eq!(
            QrEncoding::encode(payload),
            QrEncoding::encode(payload),
            "the same payload encodes the same matrix"
        );
    }
}
