//! Styled terminal text rendering for Rex prompt and service preview panels.

use gpui::{
    AnyElement, FontStyle, FontWeight, Hsla, StyledText, TextRun, UnderlineStyle, div, prelude::*,
    rgb,
};

use crate::rex::terminal_text::{StyledRun, parse_runs};
use crate::ui::px;
use crate::ui::theme::Theme;

fn color(components: [u8; 3]) -> Hsla {
    let [red, green, blue] = components;
    rgb((u32::from(red) << 16) | (u32::from(green) << 8) | u32::from(blue)).into()
}

fn terminal_runs(raw: &str, vt: bool, default_color: Hsla) -> (String, Vec<TextRun>) {
    let mut text = String::new();
    let mut runs = Vec::new();
    for StyledRun {
        text: run_text,
        foreground,
        background,
        bold,
        italic,
        underline,
    } in parse_runs(raw, vt)
    {
        if run_text.is_empty() {
            continue;
        }
        let len = run_text.len();
        text.push_str(&run_text);
        let mut run = TextRun {
            len,
            font: gpui::font("Menlo"),
            color: default_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        if let Some(foreground) = foreground {
            run.color = color(foreground);
        }
        if let Some(background) = background {
            run.background_color = Some(color(background));
        }
        if bold {
            run.font.weight = FontWeight::BOLD;
        }
        if italic {
            run.font.style = FontStyle::Italic;
        }
        if underline {
            run.underline = Some(UnderlineStyle {
                thickness: px(1.),
                color: Some(run.color),
                wavy: false,
            });
        }
        runs.push(run);
    }
    (text, runs)
}

/// Render terminal `vt` (or plain) output with their colors and styles.
/// Callers set the parent's font size and line height (Menlo) so the text
/// inherits the same layout as the surrounding terminal panel.
pub(crate) fn styled_terminal(
    raw: &str,
    vt: bool,
    theme: &Theme,
    font_size: f32,
    line_height: f32,
) -> AnyElement {
    let (text, runs) = terminal_runs(raw, vt, theme.foreground);
    if text.is_empty() {
        return div().into_any_element();
    }
    div()
        .font_family("Menlo")
        .text_size(px(font_size))
        .line_height(px(line_height))
        .text_color(theme.foreground)
        .child(StyledText::new(text).with_runs(runs))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::rgba;

    fn foreground() -> Hsla {
        rgba(0x112233ff).into()
    }

    #[test]
    fn terminal_runs_preserve_sgr_colors_and_styles() {
        let (text, runs) = terminal_runs("\x1b[1;31mred\x1b[0m plain", true, foreground());
        assert_eq!(text, "red plain");
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].len, 3);
        assert_eq!(runs[0].color, color([205, 0, 0]));
        assert_eq!(runs[0].font.weight, FontWeight::BOLD);
        assert_eq!(runs[1].len, 6);
        assert_eq!(runs[1].color, foreground());
        assert_eq!(runs[1].font.weight, FontWeight::NORMAL);
    }

    #[test]
    fn terminal_runs_keep_plain_text_untouched() {
        let (text, runs) = terminal_runs("\x1b[31mnot parsed", false, foreground());
        assert_eq!(text, "\x1b[31mnot parsed");
        assert_eq!(runs.len(), 1);
        assert_eq!(runs[0].len, text.len());
    }

    #[test]
    fn terminal_runs_cover_italic_underline_and_background() {
        let (_, runs) = terminal_runs("\x1b[3;4;48;2;1;2;3mx", true, foreground());
        assert_eq!(runs[0].font.style, FontStyle::Italic);
        assert!(runs[0].underline.is_some());
        assert_eq!(runs[0].background_color, Some(color([1, 2, 3])));
    }
}
