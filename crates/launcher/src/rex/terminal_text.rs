//! Terminal `vt` output parsing (§8).
//!
//! SGR colors/styles are kept as styled runs, cursor-forward becomes spaces,
//! other escape sequences are dropped, and indexed colors resolve through the
//! xterm 256-color palette. `render_plain` flattens the runs for the preview
//! panel, which currently paints plain text.

/// One contiguous run of terminal text with its resolved SGR style.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StyledRun {
    pub text: String,
    pub foreground: Option<[u8; 3]>,
    pub background: Option<[u8; 3]>,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Style {
    foreground: Option<[u8; 3]>,
    background: Option<[u8; 3]>,
    bold: bool,
    italic: bool,
    underline: bool,
}

/// Resolve an xterm indexed color (0–255) to RGB.
pub fn xterm_color(index: u8) -> [u8; 3] {
    const ANSI: [[u8; 3]; 16] = [
        [0, 0, 0],
        [205, 0, 0],
        [0, 205, 0],
        [205, 205, 0],
        [0, 0, 238],
        [205, 0, 205],
        [0, 205, 205],
        [229, 229, 229],
        [127, 127, 127],
        [255, 0, 0],
        [0, 255, 0],
        [255, 255, 0],
        [92, 92, 255],
        [255, 0, 255],
        [0, 255, 255],
        [255, 255, 255],
    ];
    match index {
        0..=15 => ANSI[index as usize],
        16..=231 => {
            const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
            let n = index - 16;
            [
                LEVELS[(n / 36) as usize],
                LEVELS[((n / 6) % 6) as usize],
                LEVELS[(n % 6) as usize],
            ]
        }
        232..=255 => {
            let level = 8 + (index - 232) * 10;
            [level, level, level]
        }
    }
}

fn push_run(runs: &mut Vec<StyledRun>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    if let Some(last) = runs.last_mut()
        && last.foreground == style.foreground
        && last.background == style.background
        && last.bold == style.bold
        && last.italic == style.italic
        && last.underline == style.underline
    {
        last.text.push_str(text);
        return;
    }
    runs.push(StyledRun {
        text: text.to_owned(),
        foreground: style.foreground,
        background: style.background,
        bold: style.bold,
        italic: style.italic,
        underline: style.underline,
    });
}

/// Parse terminal text into styled runs. When `vt` is false the input is one
/// unstyled run.
pub fn parse_runs(text: &str, vt: bool) -> Vec<StyledRun> {
    if !vt {
        return if text.is_empty() {
            Vec::new()
        } else {
            vec![StyledRun {
                text: text.to_owned(),
                foreground: None,
                background: None,
                bold: false,
                italic: false,
                underline: false,
            }]
        };
    }
    let mut runs: Vec<StyledRun> = Vec::new();
    let mut style = Style::default();
    let mut index = 0;
    let bytes = text.as_bytes();
    let mut plain = String::new();
    while index < bytes.len() {
        let byte = bytes[index];
        if byte != 0x1b {
            let ch = text[index..].chars().next().unwrap();
            plain.push(ch);
            index += ch.len_utf8();
            continue;
        }
        push_run(&mut runs, &plain, style);
        plain.clear();
        index += 1;
        if index >= bytes.len() {
            break;
        }
        match bytes[index] {
            b'[' => {
                index += 1;
                let start = index;
                while index < bytes.len() && !(0x40..=0x7e).contains(&bytes[index]) {
                    index += 1;
                }
                if index >= bytes.len() {
                    break;
                }
                let command = bytes[index] as char;
                let params_text = &text[start..index];
                if command == 'm' {
                    apply_sgr(params_text, &mut style);
                } else if command == 'C' {
                    let count = params_text
                        .split(';')
                        .next_back()
                        .and_then(|value| value.parse::<usize>().ok())
                        .filter(|count| *count > 0)
                        .unwrap_or(1);
                    push_run(&mut runs, &" ".repeat(count), style);
                }
                index += 1;
            }
            b']' => {
                // OSC sequence: consume until BEL or ST.
                index += 1;
                while index < bytes.len() {
                    if bytes[index] == 0x07 {
                        index += 1;
                        break;
                    }
                    if bytes[index] == 0x1b && index + 1 < bytes.len() && bytes[index + 1] == b'\\'
                    {
                        index += 2;
                        break;
                    }
                    index += 1;
                }
            }
            b'(' | b')' => {
                index = (index + 1).min(bytes.len());
            }
            _ => {
                index += 1;
            }
        }
    }
    push_run(&mut runs, &plain, style);
    runs
}

fn apply_sgr(params_text: &str, style: &mut Style) {
    let params: Vec<&str> = if params_text.is_empty() {
        vec!["0"]
    } else {
        params_text.split(';').collect()
    };
    let mut index = 0;
    while index < params.len() {
        let param = params[index].parse::<u16>().unwrap_or(0);
        match param {
            0 => *style = Style::default(),
            1 => style.bold = true,
            3 => style.italic = true,
            4 => style.underline = true,
            22 => style.bold = false,
            23 => style.italic = false,
            24 => style.underline = false,
            30..=37 => style.foreground = Some(xterm_color((param - 30) as u8)),
            39 => style.foreground = None,
            40..=47 => style.background = Some(xterm_color((param - 40) as u8)),
            49 => style.background = None,
            90..=97 => style.foreground = Some(xterm_color((param - 90 + 8) as u8)),
            100..=107 => style.background = Some(xterm_color((param - 100 + 8) as u8)),
            38 | 48 => {
                let target_foreground = param == 38;
                let Some(kind) = params.get(index + 1).and_then(|v| v.parse::<u16>().ok()) else {
                    break;
                };
                if kind == 5 {
                    if let Some(value) = params.get(index + 2).and_then(|v| v.parse::<u8>().ok()) {
                        let color = xterm_color(value);
                        if target_foreground {
                            style.foreground = Some(color);
                        } else {
                            style.background = Some(color);
                        }
                    }
                    index += 2;
                } else if kind == 2 {
                    let rgb = (
                        params.get(index + 2).and_then(|v| v.parse::<u8>().ok()),
                        params.get(index + 3).and_then(|v| v.parse::<u8>().ok()),
                        params.get(index + 4).and_then(|v| v.parse::<u8>().ok()),
                    );
                    if let (Some(r), Some(g), Some(b)) = rgb {
                        if target_foreground {
                            style.foreground = Some([r, g, b]);
                        } else {
                            style.background = Some([r, g, b]);
                        }
                    }
                    index += 4;
                }
            }
            _ => {}
        }
        index += 1;
    }
}

/// Flatten parsed runs to plain text for the preview panel.
pub fn render_plain(text: &str, vt: bool) -> String {
    parse_runs(text, vt)
        .into_iter()
        .map(|run| run.text)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_is_returned_unchanged() {
        assert_eq!(render_plain("a\x1b[31mb", false), "a\x1b[31mb");
        assert_eq!(parse_runs("", true), Vec::new());
    }

    #[test]
    fn vt_strips_sgr_converts_cursor_forward_and_drops_osc() {
        assert_eq!(
            render_plain("\x1b[31mred\x1b[0m\x1b[3C!\x1b]0;title\x07done", true),
            "red   !done"
        );
        assert_eq!(render_plain("line\r\nnext", true), "line\r\nnext");
    }

    #[test]
    fn sgr_styles_and_xterm_palette_are_kept_in_runs() {
        let runs = parse_runs("\x1b[1;38;5;196;48;2;1;2;3mhi\x1b[0m!", true);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].text, "hi");
        assert_eq!(runs[0].foreground, Some([255, 0, 0]));
        assert_eq!(runs[0].background, Some([1, 2, 3]));
        assert!(runs[0].bold);
        assert!(!runs[1].bold);
        assert_eq!(runs[1].text, "!");
        assert_eq!(xterm_color(0), [0, 0, 0]);
        assert_eq!(xterm_color(15), [255, 255, 255]);
        assert_eq!(xterm_color(16), [0, 0, 0]);
        assert_eq!(xterm_color(231), [255, 255, 255]);
        assert_eq!(xterm_color(232), [8, 8, 8]);
        assert_eq!(xterm_color(255), [238, 238, 238]);
    }

    #[test]
    fn italic_underline_and_color_reset() {
        let runs = parse_runs("\x1b[3;4;31ma\x1b[23;24;39mb", true);
        assert!(runs[0].italic && runs[0].underline);
        assert!(runs[0].foreground.is_some());
        assert!(!runs[1].italic && !runs[1].underline);
        assert_eq!(runs[1].foreground, None);
    }
}
