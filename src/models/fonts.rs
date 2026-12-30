//! The typefaces used by the PDF models, embedded in the binary.
//!
//! DM Sans (roman + italic) and Geist Mono variable fonts; the DM Sans files
//! are patched to cover the full Teletex character set (see
//! `src/models/fonts/DM_Sans/modifications.md`).

use std::sync::OnceLock;

use textris_pdf::fonts::Fonts;

static DM_SANS: &[u8] = include_bytes!("fonts/DM_Sans/DMSans-Variable.ttf");
static DM_SANS_ITALIC: &[u8] = include_bytes!("fonts/DM_Sans/DMSans-Italic-Variable.ttf");
static GEIST_MONO: &[u8] = include_bytes!("fonts/Geist_Mono/GeistMono-Variable.ttf");

/// The shared, lazily-initialized font set (parsing fonts is done once per
/// process).
pub fn fonts() -> &'static Fonts {
    static FONTS: OnceLock<Fonts> = OnceLock::new();
    FONTS.get_or_init(|| {
        Fonts::from_variable(DM_SANS, DM_SANS_ITALIC, GEIST_MONO)
            .expect("embedded fonts should parse")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::form::is_teletex_char;
    use textris_pdf::fonts::Style;

    #[test]
    fn dm_sans_has_a_glyph_for_every_teletex_char() {
        for style in [
            Style::Regular,
            Style::Bold,
            Style::Italic,
            Style::BoldItalic,
        ] {
            for c in ('\0'..='\u{FFFF}').filter(|c| is_teletex_char(*c)) {
                let shaped = fonts().shape(style, &c.to_string());
                // A missing glyph is glyph 0, or a base letter plus a separate accent.
                assert!(
                    matches!(&*shaped.glyphs, [glyph] if glyph.glyph_id.to_u32() != 0),
                    "{style:?} has no glyph for {c:?}"
                );
            }
        }
    }
}
