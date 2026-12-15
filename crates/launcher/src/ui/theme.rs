use crate::protocol::ThemePalette;
use gpui::{Hsla, Rgba, rgba};
use std::collections::BTreeMap;

/// Semantic colours for one launcher window.
///
/// Every role is explicit. `selection` and `on_selection` are opaque because
/// the window interior is opaque and rows composite over it; the only derived
/// translucent colour is text selection inside the search field.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Theme {
    pub background: Hsla,
    pub foreground: Hsla,
    pub muted: Hsla,
    pub accent: Hsla,
    pub divider: Hsla,
    /// Opaque selected-row fill.
    pub selection: Hsla,
    /// Opaque title and meta colour on a selected row.
    pub on_selection: Hsla,
    /// SF Symbol tint; defaults to `accent`.
    pub symbol: Hsla,
    /// Inline failure text.
    pub error: Hsla,
}

pub(crate) fn theme() -> Theme {
    Theme {
        background: rgba(0x000000ff).into(),
        foreground: rgba(0xd3c6aaff).into(),
        muted: rgba(0x859289ff).into(),
        accent: rgba(0xa7c080ff).into(),
        divider: rgba(0x343f44ff).into(),
        selection: rgba(0x5c5a4dff).into(),
        on_selection: rgba(0xf0e6ccff).into(),
        symbol: rgba(0xa7c080ff).into(),
        error: rgba(0xe67e80ff).into(),
    }
}

impl Theme {
    /// A distant theme filmstrip card. The only derived opaque surface.
    pub(crate) fn panel(&self) -> Hsla {
        mix(self.foreground, self.background, 0.06)
    }

    /// Text selection inside the search field. Translucent because it sits
    /// over glyphs, which must stay readable.
    pub(crate) fn text_selection(&self) -> Hsla {
        self.accent.opacity(0.35)
    }

    /// Alternating metadata rows in the preview pane.
    pub(crate) fn metadata_stripe(&self) -> Hsla {
        mix(self.selection, self.background, 0.45)
    }

    /// True when this palette's selected fill is too close to its surface to
    /// identify selection on its own. The renderer then adds the 2 pt accent
    /// bar as a second cue (D5/§12).
    pub(crate) fn selection_needs_bar(&self) -> bool {
        contrast(self.selection, self.background) < 3.0
    }

    /// Map a validated mac-themer palette to the launcher's semantic colours.
    ///
    /// The service validates every required colour before publishing, but this
    /// stays total: a missing key falls back to the documented role or the
    /// embedded default rather than panicking a live window. The palette's
    /// `alpha_byte` is deliberately ignored: the window is opaque.
    pub(crate) fn from_palette(palette: &ThemePalette) -> Theme {
        let default = theme();
        let background = hex(&palette.tokens, "surface", 255).unwrap_or(default.background);
        let foreground = hex(&palette.bar, "label", 255)
            .or_else(|| hex(&palette.tokens, "on_surface", 255))
            .unwrap_or(default.foreground);
        let muted = hex(&palette.bar, "muted", 255)
            .or_else(|| hex(&palette.tokens, "muted", 255))
            .unwrap_or(default.muted);
        let accent = hex(&palette.palette, "accent", 255)
            .or_else(|| hex(&palette.border, "active", 255))
            .unwrap_or(default.accent);
        let divider = hex(&palette.tokens, "outline_variant", 255).unwrap_or(default.divider);
        let selection = hex(&palette.palette, "selection_background", 255)
            .unwrap_or_else(|| mix(accent, background, 0.18));
        let best_fallback = if contrast(foreground, selection) >= contrast(background, selection) {
            foreground
        } else {
            background
        };
        let mut on_selection =
            hex(&palette.palette, "selection_foreground", 255).unwrap_or(best_fallback);
        if contrast(on_selection, selection) < 4.5 {
            let black: Hsla = rgba(0x000000ff).into();
            let white: Hsla = rgba(0xffffffff).into();
            on_selection = if contrast(black, selection) >= contrast(white, selection) {
                black
            } else {
                white
            };
        }
        let error = hex(&palette.tokens, "error", 255)
            .or_else(|| hex(&palette.bar, "red", 255))
            .unwrap_or(default.error);
        Theme {
            background,
            foreground,
            muted,
            accent,
            divider,
            selection,
            on_selection,
            symbol: accent,
            error,
        }
    }
}

/// Mix `tint` into `base` in sRGB and return an opaque colour.
pub(crate) fn mix(tint: Hsla, base: Hsla, amount: f32) -> Hsla {
    let tint: Rgba = tint.into();
    let base: Rgba = base.into();
    let at = |a: f32, b: f32| a + (b - a) * amount;
    Rgba {
        r: at(base.r, tint.r),
        g: at(base.g, tint.g),
        b: at(base.b, tint.b),
        a: 1.,
    }
    .into()
}

/// WCAG relative luminance of an opaque-ish sRGB colour. Alpha is ignored:
/// every role compared here is composited over an opaque surface.
fn luminance(color: Hsla) -> f32 {
    let rgba: Rgba = color.into();
    let channel = |value: f32| {
        if value <= 0.03928 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(rgba.r) + 0.7152 * channel(rgba.g) + 0.0722 * channel(rgba.b)
}

/// WCAG contrast ratio between two colours.
pub(crate) fn contrast(a: Hsla, b: Hsla) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    let (light, dark) = if la >= lb { (la, lb) } else { (lb, la) };
    (light + 0.05) / (dark + 0.05)
}

/// Parse one `#rrggbb` colour published by a provider. Malformed values are
/// rejected rather than guessed.
pub(crate) fn parse_color(value: &str) -> Option<Hsla> {
    let value = value.trim().trim_start_matches('#');
    if value.len() != 6 {
        return None;
    }
    let rgb = u32::from_str_radix(value, 16).ok()?;
    Some(rgba((rgb << 8) | 0xff).into())
}

/// Parse one `#rrggbb` color into an HSLA value, or `None` if the key is absent
/// or malformed. `alpha` is a 0..=255 byte.
fn hex(map: &BTreeMap<String, String>, key: &str, alpha: u8) -> Option<Hsla> {
    let value = u32::from_str_radix(map.get(key)?.trim_start_matches('#'), 16).ok()?;
    Some(rgba((value << 8) | u32::from(alpha)).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ThemePalette;
    use gpui::rgba;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn palette() -> ThemePalette {
        ThemePalette {
            schema: 1,
            slug: "test".into(),
            name: "Test".into(),
            variant: "dark".into(),
            alpha_byte: 128,
            palette: map(&[
                ("accent", "#7aa2f7"),
                ("selection_background", "#203040"),
                ("selection_foreground", "#e0e8f0"),
            ]),
            tokens: map(&[
                ("surface", "#010203"),
                ("outline_variant", "#112233"),
                ("on_surface", "#c0c0c0"),
                ("error", "#ff0000"),
            ]),
            border: map(&[("active", "#445566")]),
            bar: map(&[
                ("label", "#aabbcc"),
                ("muted", "#778899"),
                ("red", "#aa0000"),
            ]),
        }
    }

    #[test]
    fn default_theme_uses_the_raymarch_palette() {
        let theme = theme();
        assert_eq!(theme.background, rgba(0x000000ff).into());
        assert_eq!(theme.foreground, rgba(0xd3c6aaff).into());
        assert_eq!(theme.muted, rgba(0x859289ff).into());
        assert_eq!(theme.accent, rgba(0xa7c080ff).into());
        assert_eq!(theme.divider, rgba(0x343f44ff).into());
        assert_eq!(theme.selection, rgba(0x5c5a4dff).into());
        assert_eq!(theme.on_selection, rgba(0xf0e6ccff).into());
        assert_eq!(theme.symbol, theme.accent);
        assert_eq!(theme.error, rgba(0xe67e80ff).into());
        assert!(
            !theme.selection_needs_bar(),
            "the default selection fill clears the 3:1 guard"
        );
        assert!(contrast(theme.selection, theme.background) >= 3.0);
        assert!(contrast(theme.on_selection, theme.selection) >= 4.5);
    }

    #[test]
    fn palette_maps_documented_roles_and_a_solid_background() {
        let theme = Theme::from_palette(&palette());
        // The palette's alpha byte is ignored: the window is opaque.
        assert_eq!(theme.background, rgba(0x010203ff).into());
        assert_eq!(theme.foreground, rgba(0xaabbccff).into());
        assert_eq!(theme.muted, rgba(0x778899ff).into());
        assert_eq!(theme.accent, rgba(0x7aa2f7ff).into());
        assert_eq!(theme.divider, rgba(0x112233ff).into());
        assert_eq!(theme.selection, rgba(0x203040ff).into());
        assert_eq!(theme.on_selection, rgba(0xe0e8f0ff).into());
        assert_eq!(theme.symbol, theme.accent);
        assert_eq!(theme.error, rgba(0xff0000ff).into());
        assert_eq!(theme.selection.a, 1.0);
        assert_eq!(theme.on_selection.a, 1.0);
    }

    #[test]
    fn derived_helpers_stay_translucent_only_where_they_composite() {
        let theme = theme();
        // Panel is opaque: it stands in for a distant card on an opaque window.
        assert_eq!(theme.panel().a, 1.0);
        assert_eq!(theme.panel(), mix(theme.foreground, theme.background, 0.06));
        // Metadata stripes resolve selection over the background.
        assert_eq!(theme.metadata_stripe().a, 1.0);
        assert_eq!(
            theme.metadata_stripe(),
            mix(theme.selection, theme.background, 0.45)
        );
        // Text selection sits over glyphs, so it stays a wash.
        let wash = theme.text_selection();
        assert!(wash.a > 0.3 && wash.a < 0.4);
    }

    #[test]
    fn missing_roles_fall_back_in_documented_order() {
        let mut missing = palette();
        missing.tokens.clear();
        missing.bar.clear();
        missing.palette.remove("accent");
        missing.palette.remove("selection_background");
        missing.palette.remove("selection_foreground");
        missing.border.clear();
        let fallback = Theme::from_palette(&missing);
        let default = theme();
        assert_eq!(fallback.background, default.background);
        assert_eq!(fallback.foreground, default.foreground);
        assert_eq!(fallback.muted, default.muted);
        // Accent falls back to border.active, then the default accent.
        assert_eq!(fallback.accent, default.accent);
        // The fallback selection is a derived mix of accent into the surface,
        // not the default warm grey, and stays opaque.
        assert_eq!(
            fallback.selection,
            mix(default.accent, default.background, 0.18)
        );
        assert_eq!(fallback.selection.a, 1.0);
        // Error falls back to bar.red then the default error.
        let mut red_only = palette();
        red_only.tokens.remove("error");
        assert_eq!(
            Theme::from_palette(&red_only).error,
            rgba(0xaa0000ff).into()
        );
        let mut malformed = palette();
        malformed
            .tokens
            .insert("outline_variant".into(), "not-a-color".into());
        assert_eq!(Theme::from_palette(&malformed).divider, default.divider);
    }

    #[test]
    fn low_contrast_on_selection_is_replaced_by_black_or_white() {
        let mut low = palette();
        low.palette
            .insert("selection_foreground".into(), "#202830".into());
        let theme = Theme::from_palette(&low);
        assert!(contrast(theme.on_selection, theme.selection) >= 4.5);
        let black: Hsla = rgba(0x000000ff).into();
        let white: Hsla = rgba(0xffffffff).into();
        let expected = if contrast(black, theme.selection) >= contrast(white, theme.selection) {
            black
        } else {
            white
        };
        assert_eq!(theme.on_selection, expected);
    }

    #[test]
    fn low_contrast_selection_keeps_palette_and_requests_the_accent_bar() {
        let mut low = palette();
        low.tokens.insert("surface".into(), "#101010".into());
        low.palette
            .insert("selection_background".into(), "#181818".into());
        let theme = Theme::from_palette(&low);
        assert_eq!(theme.selection, rgba(0x181818ff).into());
        assert!(
            theme.selection_needs_bar(),
            "a selected fill below 3:1 needs the 2pt accent bar"
        );
    }
}
