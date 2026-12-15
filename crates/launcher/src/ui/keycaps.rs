//! Outlined keycap rendering shared by the footer, actions overlay and
//! confirmation/input surfaces.
//!
//! Widths are deterministic from the visible label so a hint never reflows
//! between paints. Keycaps are visual only; the containing hint owns clicks
//! and exposes the full accessible label.

use gpui::{Div, Hsla, div, prelude::*};

use crate::ui::px;

pub(crate) const KEYCAP_H: f32 = 18.;
pub(crate) const KEYCAP_STROKE: f32 = 1.5;
pub(crate) const KEYCAP_MIN_W: f32 = 18.;
pub(crate) const KEYCAP_GAP: f32 = 4.;
pub(crate) const KEYCAP_INSET: f32 = 5.;
pub(crate) const KEYCAP_RADIUS: f32 = 4.;
pub(crate) const KEYCAP_FONT: f32 = 11.;
pub(crate) const KEYCAP_LINE: f32 = 13.;
/// Menlo 11 pt advance is roughly 6.6 points.
const GLYPH_ADVANCE: f32 = 6.6;

/// Width of one keycap. Single glyphs use the 18 pt minimum; `Esc` is 31 as
/// in the reference.
pub(crate) fn key_width(label: &str) -> f32 {
    match label {
        "Esc" => 31.0,
        "Tab" => 27.0,
        "Return" => 47.0,
        _ => {
            let glyphs = label.chars().count() as f32;
            (glyphs * GLYPH_ADVANCE + KEYCAP_INSET * 2.0).max(KEYCAP_MIN_W)
        }
    }
}

/// Total width of a key cluster, including the 4 pt gaps. `⌘K` is 40 and a
/// lone `Esc` is 31.
pub(crate) fn keys_width(keys: &[&str]) -> f32 {
    if keys.is_empty() {
        return 0.;
    }
    keys.iter().map(|key| key_width(key)).sum::<f32>()
        + KEYCAP_GAP * (keys.len().saturating_sub(1) as f32)
}

/// Split a visual key spec into individual caps and order modifiers
/// `⌃⌥⇧⌘` before the key (`⇧⌘P`, not `⌘⇧P`). Multi-character key names stay
/// a single cap.
pub(crate) fn keys_from_spec(spec: &str) -> Vec<String> {
    if matches!(spec, "Esc" | "Tab" | "Return" | "Space") {
        return vec![spec.to_owned()];
    }
    let mut modifiers = Vec::new();
    let mut rest = Vec::new();
    for ch in spec.chars() {
        if "⌃⌥⇧⌘".contains(ch) {
            modifiers.push(ch);
        } else {
            rest.push(ch);
        }
    }
    let mut ordered = Vec::new();
    for modifier in ['⌃', '⌥', '⇧', '⌘'] {
        if modifiers.contains(&modifier) {
            ordered.push(modifier.to_string());
        }
    }
    ordered.extend(rest.into_iter().map(|ch| ch.to_string()));
    ordered
}

/// Full spoken label for a key sequence, e.g. `⌘K` → "Command K" and `Esc` →
/// "Escape". GPUI 0.2.2 has no accessibility tree, so this is exposed for the
/// platform layer and future use.
#[allow(dead_code)]
pub(crate) fn accessible_label(keys: &[&str]) -> String {
    keys.iter()
        .map(|key| match *key {
            "⌘" => "Command",
            "⌃" => "Control",
            "⌥" => "Option",
            "⇧" => "Shift",
            "↵" | "Return" => "Return",
            "Esc" => "Escape",
            "Tab" => "Tab",
            "Space" => "Space",
            "←" => "Left Arrow",
            "→" => "Right Arrow",
            "↑" => "Up Arrow",
            "↓" => "Down Arrow",
            "⌫" => "Delete",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Render one key cluster. The colours are passed explicitly so the same
/// component works on the window surface and on the selection fill.
pub(crate) fn keycaps(keys: &[&str], color: Hsla, border: Hsla) -> Div {
    div()
        .flex()
        .items_center()
        .flex_shrink_0()
        .gap(px(KEYCAP_GAP))
        .children(keys.iter().map(|key| {
            div()
                .h(px(KEYCAP_H))
                .w(px(key_width(key)))
                .flex_shrink_0()
                .rounded(px(KEYCAP_RADIUS))
                .border(px(KEYCAP_STROKE))
                .border_color(border)
                .flex()
                .items_center()
                .justify_center()
                .font_family("Menlo")
                .text_size(px(KEYCAP_FONT))
                .line_height(px(KEYCAP_LINE))
                .text_color(color)
                .child((*key).to_owned())
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keycap_widths_match_the_reference_measurements() {
        assert_eq!(key_width("⌘"), 18.);
        assert_eq!(key_width("K"), 18.);
        assert_eq!(key_width("Esc"), 31.);
        assert_eq!(keys_width(&["⌘", "K"]), 40.);
        assert_eq!(keys_width(&["Esc"]), 31.);
        assert_eq!(keys_width(&["⇧", "⌘", "P"]), 62.);
        assert_eq!(KEYCAP_H, 18.);
        assert_eq!(KEYCAP_GAP, 4.);
    }

    #[test]
    fn modifier_order_and_accessible_labels_are_canonical() {
        assert_eq!(keys_from_spec("⌘K"), vec!["⌘", "K"]);
        assert_eq!(keys_from_spec("⌘⇧P"), vec!["⇧", "⌘", "P"]);
        assert_eq!(keys_from_spec("Esc"), vec!["Esc"]);
        assert_eq!(accessible_label(&["⌘", "K"]), "Command K");
        assert_eq!(accessible_label(&["Esc"]), "Escape");
        assert_eq!(accessible_label(&["⇧", "⌘", "P"]), "Shift Command P");
    }
}
