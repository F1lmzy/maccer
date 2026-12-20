//! Frontend-only row descriptors and icon resolution.
//!
//! `Item.provider`, `Item.subtitle` and `Item.payload` already carry what the
//! right meta column and the home symbol grid need. No core model or protocol
//! field is added for this port.

use crate::core::{IconDescriptor, Item};
use std::path::Path;

/// Longest meta label before an end ellipsis is applied by layout; path-like
/// labels are head-truncated so the closest directory stays visible.
pub(crate) const MAX_META_CHARS: usize = 32;

/// The descriptor shown in the row's right meta column, from §7.2.
pub(crate) fn row_meta(item: &Item) -> Option<String> {
    match item.provider.0.as_str() {
        "menu" => None,
        "apps" => Some(
            item.subtitle
                .clone()
                .unwrap_or_else(|| "Application".into()),
        ),
        "files" => files_meta(item),
        "calculator" => calculator_meta(item),
        "clipboard" => clipboard_meta(item),
        "web" => web_meta(item),
        "shell" => Some("Command".into()),
        "themes" => themes_meta(item),
        "wallpapers" => wallpaper_meta(item),
        "picker" => Some("Provider".into()),
        provider => provider_display_name(provider),
    }
}

fn files_meta(item: &Item) -> Option<String> {
    let directory = item.title.ends_with('/');
    let parent = item
        .payload
        .get("path")
        .and_then(|value| value.as_str())
        .and_then(|path| Path::new(path).parent())
        .map(|parent| parent.to_string_lossy().into_owned())
        .or_else(|| item.subtitle.clone());
    if let Some(parent) = parent.filter(|parent| !parent.is_empty()) {
        let compact = compact_home(&parent);
        return Some(head_truncate(&compact, MAX_META_CHARS));
    }
    Some(if directory { "Folder" } else { "File" }.into())
}

fn compact_home(path: &str) -> String {
    let Some(home) = dirs::home_dir() else {
        return path.to_owned();
    };
    let home = home.to_string_lossy();
    if path == home {
        return "~".into();
    }
    let prefix = format!("{home}/");
    if let Some(rest) = path.strip_prefix(&prefix) {
        return format!("~/{rest}");
    }
    path.to_owned()
}

fn calculator_meta(item: &Item) -> Option<String> {
    if let Some(expression) = item
        .payload
        .get("expression")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|expression| !expression.is_empty())
    {
        return Some(if expression.chars().count() <= MAX_META_CHARS {
            expression.to_owned()
        } else {
            "Calculation".into()
        });
    }
    if let Some(subtitle) = item.subtitle.as_ref() {
        let first = subtitle.split(" · ").next().unwrap_or(subtitle).trim();
        if !first.is_empty() && first.chars().count() <= MAX_META_CHARS {
            return Some(first.to_owned());
        }
    }
    Some("Calculation".into())
}

fn clipboard_meta(item: &Item) -> Option<String> {
    let subtitle = item.subtitle.as_deref().unwrap_or_default();
    if subtitle == "Pinned" {
        return Some("Pinned".into());
    }
    if matches!(item.title.as_str(), "PNG Image" | "TIFF Image") {
        return Some("Image".into());
    }
    if subtitle.starts_with("Text") {
        return Some("Text".into());
    }
    if subtitle.is_empty() {
        Some("Text".into())
    } else {
        Some(subtitle.to_owned())
    }
}

fn web_meta(item: &Item) -> Option<String> {
    if let Some(engine) = item
        .title
        .strip_prefix("Search with ")
        .map(str::trim)
        .filter(|engine| !engine.is_empty() && engine.chars().count() <= MAX_META_CHARS)
    {
        return Some(engine.to_owned());
    }
    Some(
        item.subtitle
            .clone()
            .filter(|subtitle| !subtitle.is_empty())
            .unwrap_or_else(|| "Web".into()),
    )
}

fn themes_meta(item: &Item) -> Option<String> {
    // Palette rows carry their long slug/variant/wallpaper subtitle; the row
    // descriptor is simply "Theme". Scope commands have a short human subtitle
    // ("Paste a repository link") that fits the column.
    if item.id.0.starts_with("themes:") {
        return Some("Theme".into());
    }
    item.subtitle
        .as_ref()
        .filter(|subtitle| {
            let length = subtitle.chars().count();
            length > 0 && length <= 24 && !subtitle.contains(" · ")
        })
        .cloned()
        .or_else(|| Some("Theme".into()))
}

fn wallpaper_meta(item: &Item) -> Option<String> {
    if let Some(subtitle) = item.subtitle.as_deref() {
        let theme = subtitle.split(" · ").next().unwrap_or(subtitle).trim();
        if !theme.is_empty() {
            return Some(head_truncate(theme, MAX_META_CHARS));
        }
    }
    if let Some(theme) = item
        .payload
        .get("theme")
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|theme| !theme.is_empty())
    {
        return Some(head_truncate(theme, MAX_META_CHARS));
    }
    Some("Wallpaper".into())
}

fn provider_display_name(provider: &str) -> Option<String> {
    if provider.is_empty() {
        return None;
    }
    let mut chars = provider.chars();
    let first = chars.next()?;
    Some(first.to_uppercase().chain(chars).collect())
}

/// Truncate from the head when a path-like string exceeds `max_chars`.
pub(crate) fn head_truncate(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars || max_chars == 0 {
        return text.to_owned();
    }
    let keep = max_chars.saturating_sub(1);
    let skip = count - keep;
    let tail: String = text.chars().skip(skip).collect();
    format!("…{tail}")
}

/// Approximate Menlo 13 pt advance used for shared meta column sizing.
pub(crate) const META_CHAR_W: f32 = 7.8;

pub(crate) fn meta_text_width(text: &str) -> f32 {
    text.chars().count() as f32 * META_CHAR_W
}

/// Shared start-aligned meta column width across the visible rows, capped at
/// 55% of the row width. `None` when no visible row has meta.
pub(crate) fn meta_column_width<'a>(
    metas: impl IntoIterator<Item = &'a str>,
    row_width: f32,
) -> Option<f32> {
    let widest = metas
        .into_iter()
        .map(meta_text_width)
        .fold(0.0_f32, f32::max);
    (widest > 0.0).then(|| widest.min(row_width * 0.55))
}

/// SF Symbol for a provider on the home screen (§7.4).
pub(crate) fn home_symbol(provider: &str) -> &'static str {
    match provider {
        "apps" => "square.grid.2x2",
        "calculator" => "plus.forwardslash.minus",
        "files" => "folder",
        "clipboard" => "doc.on.clipboard",
        "shell" => "terminal",
        "web" => "globe",
        "themes" => "paintpalette",
        "wallpapers" => "photo",
        "taildrop" => "arrow.up.arrow.down",
        _ => "command",
    }
}

/// Resolve a row's SF Symbol, if one applies. Resolution order (§8.1):
/// 1. bundle/file artwork (handled before this by the icon caller),
/// 2. glyph with a specific mapping,
/// 3. provider fallback,
/// 4. text glyph fallback (returned as `None` here and drawn by the row).
pub(crate) fn item_symbol(item: &Item) -> Option<String> {
    if item.provider.0 == "menu" {
        return Some(home_symbol(&item.id.0).into());
    }
    if item.provider.0 == "picker" {
        let provider = item
            .payload
            .get("provider")
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        return Some(home_symbol(provider).into());
    }
    if item.provider.0 == "clipboard" && matches!(item.title.as_str(), "PNG Image" | "TIFF Image") {
        return Some("photo".into());
    }
    if let Some(IconDescriptor::Text(glyph)) = &item.icon {
        let glyph = glyph.trim();
        let mapped = match glyph {
            "▸" => Some("folder"),
            "▤" => Some("doc"),
            "=" => Some("plus.forwardslash.minus"),
            "↗" => Some("arrow.up.right"),
            "↻" => Some("arrow.clockwise"),
            "⇅" => Some("arrow.up.arrow.down"),
            "⇣" => Some("arrow.down.circle"),
            "›" if item.provider.0 == "shell" => Some("terminal"),
            _ => None,
        };
        if let Some(symbol) = mapped {
            return Some(symbol.into());
        }
    }
    let fallback = match item.provider.0.as_str() {
        "clipboard" => Some("doc.on.clipboard"),
        "themes" => Some("paintpalette"),
        "wallpapers" => Some("photo"),
        "shell" => Some("terminal"),
        "web" => Some("globe"),
        "taildrop" => Some("arrow.up.arrow.down"),
        "files" => Some(if item.title.ends_with('/') {
            "folder"
        } else {
            "doc"
        }),
        _ => None,
    };
    fallback.map(str::to_owned)
}

/// The existing text glyph, for the final fallback.
pub(crate) fn text_glyph(item: &Item) -> Option<String> {
    if item.provider.0 == "menu" || item.provider.0 == "picker" {
        return None;
    }
    match &item.icon {
        Some(IconDescriptor::Text(text)) if !text.starts_with("image://") => {
            let text = text.trim();
            (!text.is_empty() && text != "•").then(|| text.to_owned())
        }
        _ => None,
    }
}

/// A text glyph used only when no SF Symbol can be rasterized (non-macOS or a
/// missing symbol). It never falls back to the title's first letter.
pub(crate) fn fallback_glyph(item: &Item) -> Option<String> {
    if let Some(glyph) = text_glyph(item) {
        return Some(glyph);
    }
    let glyph = match item.provider.0.as_str() {
        "files" => {
            if item.title.ends_with('/') {
                "▸"
            } else {
                "▤"
            }
        }
        "calculator" => "=",
        "shell" => "›",
        "web" => "↗",
        "clipboard" if matches!(item.title.as_str(), "PNG Image" | "TIFF Image") => "▧",
        "clipboard" => "▤",
        "themes" => "◧",
        "wallpapers" => "◧",
        "menu" | "picker" => "›",
        "apps" => "▦",
        _ => "•",
    };
    Some(glyph.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::{ItemId, ProviderId};
    use serde_json::json;

    fn item(provider: &str, id: &str, title: &str, subtitle: Option<&str>) -> Item {
        Item {
            id: ItemId(id.into()),
            provider: ProviderId(provider.into()),
            title: title.into(),
            subtitle: subtitle.map(str::to_owned),
            keywords: vec![],
            icon: None,
            score: 0.,
            payload: json!({}),
        }
    }

    #[test]
    fn meta_column_uses_existing_item_data() {
        assert_eq!(
            row_meta(&item("apps", "safari", "Safari", Some("Application"))).as_deref(),
            Some("Application")
        );
        assert_eq!(row_meta(&item("menu", "apps", "Applications", None)), None);
        assert_eq!(
            row_meta(&item("shell", "shell:ls", "Run: ls", None)).as_deref(),
            Some("Command")
        );
        assert_eq!(
            row_meta(&item(
                "clipboard",
                "clipboard:1",
                "PNG Image",
                Some("Pinned")
            ))
            .as_deref(),
            Some("Pinned")
        );
        assert_eq!(
            row_meta(&item(
                "clipboard",
                "clipboard:2",
                "PNG Image",
                Some("Image clipboard")
            ))
            .as_deref(),
            Some("Image")
        );
        assert_eq!(
            row_meta(&item(
                "clipboard",
                "clipboard:3",
                "hello",
                Some("Text clipboard")
            ))
            .as_deref(),
            Some("Text")
        );
        let mut calc = item("calculator", "calculator:2+2", "4", Some("2+2"));
        calc.payload = json!({"expression": "2+2"});
        assert_eq!(row_meta(&calc).as_deref(), Some("2+2"));
        calc.payload = json!({"expression": "a very long expression that exceeds the limit"});
        assert_eq!(row_meta(&calc).as_deref(), Some("Calculation"));
        assert_eq!(
            row_meta(&item(
                "wallpapers",
                "wallpapers:night:0",
                "wave.png",
                Some("night-blue · wave")
            ))
            .as_deref(),
            Some("night-blue")
        );
        assert_eq!(
            row_meta(&item(
                "themes",
                "themes:night-blue",
                "Night Blue",
                Some("night-blue · dark · preview")
            ))
            .as_deref(),
            Some("Theme")
        );
        assert_eq!(
            row_meta(&item(
                "web",
                "web:google",
                "Search with Google",
                Some("Web")
            ))
            .as_deref(),
            Some("Google")
        );
        assert_eq!(
            row_meta(&item("unknown-provider", "x", "X", None)).as_deref(),
            Some("Unknown-provider")
        );
    }

    #[test]
    fn paths_compact_home_and_truncate_from_the_head() {
        let home = dirs::home_dir().unwrap();
        let deep = home.join("Documents/Projects/very/deep/nested/directory/file.txt");
        let mut file = item("files", "file:x", "file.txt", None);
        file.payload = json!({"path": deep});
        let meta = row_meta(&file).unwrap();
        assert!(meta.chars().count() <= MAX_META_CHARS);
        assert!(meta.starts_with('…'), "{meta}");
        let short_home = home.join("Documents");
        let mut nearby = item("files", "file:z", "a.txt", None);
        nearby.payload = json!({"path": short_home.join("a.txt")});
        assert_eq!(row_meta(&nearby).as_deref(), Some("~/Documents"));
        let folder = item("files", "file:y", "Folder/", None);
        assert_eq!(row_meta(&folder).as_deref(), Some("Folder"));
    }

    #[test]
    fn meta_column_is_shared_capped_and_absent_without_meta() {
        assert_eq!(meta_column_width(Vec::<&str>::new(), 734.), None);
        let width = meta_column_width(["Application", "Application"], 734.).unwrap();
        assert!((width - meta_text_width("Application")).abs() < 0.01);
        let long = "x".repeat(200);
        let capped = meta_column_width([long.as_str()], 734.).unwrap();
        assert!((capped - 734. * 0.55).abs() < 0.01);
    }

    #[test]
    fn symbols_follow_glyph_mapping_then_provider_fallback() {
        let mut files = item("files", "file:a", "report.pdf", None);
        files.icon = Some(IconDescriptor::Text("▤".into()));
        assert_eq!(item_symbol(&files).as_deref(), Some("doc"));
        let mut shell = item("shell", "shell:ls", "Run: ls", None);
        shell.icon = Some(IconDescriptor::Text("›".into()));
        assert_eq!(item_symbol(&shell).as_deref(), Some("terminal"));
        let calc = item("calculator", "c", "2", None);
        assert_eq!(item_symbol(&calc), None);
        let mut calc = calc;
        calc.icon = Some(IconDescriptor::Text("=".into()));
        assert_eq!(
            item_symbol(&calc).as_deref(),
            Some("plus.forwardslash.minus")
        );
        let home = item("menu", "themes", "Themes", None);
        assert_eq!(item_symbol(&home).as_deref(), Some("paintpalette"));
        let unknown = item("docs", "d", "Doc", None);
        assert_eq!(item_symbol(&unknown), None);
        let fallback = item("themes", "themes:night", "Night", None);
        assert_eq!(item_symbol(&fallback).as_deref(), Some("paintpalette"));
        let image = item(
            "clipboard",
            "clipboard:1",
            "PNG Image",
            Some("Image clipboard"),
        );
        assert_eq!(item_symbol(&image).as_deref(), Some("photo"));
        let text = item("clipboard", "clipboard:2", "notes", Some("Text clipboard"));
        assert_eq!(item_symbol(&text).as_deref(), Some("doc.on.clipboard"));
    }
}
