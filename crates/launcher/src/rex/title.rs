//! Terminal-title cleaning (`AgentTitle.clean`).

/// Shell and harness names that carry no information as a terminal title.
const GENERIC_TITLES: [&str; 7] = [
    "claude",
    "claude code",
    "claude-code",
    "codex",
    "zsh",
    "bash",
    "fish",
];

/// Clean a terminal's raw title for an agent row.
///
/// Rules, in order: Pi session title extraction, `<tag>` rejection, drop all
/// leading non-alphanumeric characters, trim whitespace/newlines, reject empty
/// results and generic shell/harness names.
pub fn clean_title(raw: Option<&str>, app: &str) -> Option<String> {
    let raw = raw?;

    // Pi sets titles like `π - session - folder`; drop the folder suffix.
    // `π - folder` has no session part and is unusable as a title.
    let raw = if let Some(rest) = raw.strip_prefix("π - ") {
        let parts: Vec<&str> = rest.split(" - ").collect();
        if parts.len() <= 1 {
            return None;
        }
        parts[..parts.len() - 1].join(" - ")
    } else {
        raw.to_owned()
    };

    // Claude Code and other tools use XML-ish tags as a leading banner.
    let trimmed_start = raw.trim_start_matches([' ', '\t']);
    if starts_with_tag(trimmed_start) {
        return None;
    }

    let cleaned = raw
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim();
    if cleaned.is_empty() {
        return None;
    }
    let lower = cleaned.to_lowercase();
    if lower == app.to_lowercase() || GENERIC_TITLES.contains(&lower.as_str()) {
        return None;
    }
    Some(cleaned.to_owned())
}

/// Does the string start with an XML-ish tag `^<[A-Za-z][\w-]*>`?
fn starts_with_tag(s: &str) -> bool {
    let mut chars = s.chars();
    if chars.next() != Some('<') {
        return false;
    }
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphabetic() {
        return false;
    }
    for ch in chars {
        if ch == '>' {
            return true;
        }
        if !(ch.is_ascii_alphanumeric() || ch == '_' || ch == '-') {
            return false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_pi_session_titles_and_rejects_bare_pi_folder() {
        assert_eq!(
            clean_title(Some("π - session - folder"), "pi").as_deref(),
            Some("session")
        );
        assert_eq!(clean_title(Some("π - folder"), "pi"), None);
        assert_eq!(
            clean_title(Some("π - fix login - my project - folder"), "pi").as_deref(),
            Some("fix login - my project")
        );
    }

    #[test]
    fn rejects_tag_banners_and_spinners() {
        assert_eq!(clean_title(Some("<task-notification>"), "claude"), None);
        assert_eq!(
            clean_title(Some("<task-notification> Done"), "claude"),
            None
        );
        assert_eq!(
            clean_title(Some("✳ Fix the login bug"), "claude").as_deref(),
            Some("Fix the login bug")
        );
        assert_eq!(
            clean_title(Some("  ->  Fix it  "), "claude").as_deref(),
            Some("Fix it")
        );
    }

    #[test]
    fn keeps_leading_digits_and_rejects_generic_names() {
        assert_eq!(
            clean_title(Some("123 tests"), "claude").as_deref(),
            Some("123 tests")
        );
        for raw in [
            "claude",
            "Claude Code",
            "claude-code",
            "codex",
            "zsh",
            "bash",
            "fish",
        ] {
            assert_eq!(clean_title(Some(raw), "claude"), None, "{raw}");
        }
        assert_eq!(clean_title(Some("CLAUDE"), "claude"), None);
        assert_eq!(clean_title(Some("claude"), "codex"), None);
        assert_eq!(clean_title(Some("codex"), "codex"), None);
        assert_eq!(clean_title(Some("   "), "claude"), None);
        assert_eq!(clean_title(None, "claude"), None);
    }

    #[test]
    fn trims_trailing_whitespace_and_newlines() {
        assert_eq!(
            clean_title(Some("  Title with trailing  \n"), "claude").as_deref(),
            Some("Title with trailing")
        );
    }
}
