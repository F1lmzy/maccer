//! Fallback agent title read from Claude Code transcripts under `~/.claude`.

use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

/// Maximum bytes read from the end of a transcript.
const TAIL_BYTES: u64 = 512 * 1024;

type Cache = HashMap<PathBuf, (u64, Option<String>)>;

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Claude Code's project folder name: every non-ASCII-alphanumeric character
/// becomes `-` (including `/` and non-ASCII characters).
pub fn project_folder(cwd: &str) -> String {
    cwd.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Title for a Claude session pid, using the caller's home directory.
pub fn title_for_pid_in(home: &Path, pid: i32) -> Option<String> {
    let session_path = home
        .join(".claude")
        .join("sessions")
        .join(format!("{pid}.json"));
    let session_text = std::fs::read_to_string(&session_path).ok()?;
    let session: serde_json::Value = serde_json::from_str(&session_text).ok()?;
    let session_id = session.get("sessionId")?.as_str()?;
    let cwd = session.get("cwd")?.as_str()?;
    let transcript = home
        .join(".claude")
        .join("projects")
        .join(project_folder(cwd))
        .join(format!("{session_id}.jsonl"));
    cached_transcript_title(&transcript)
}

/// Title for a Claude session pid using the current user's home directory.
pub fn title_for_pid(pid: i32) -> Option<String> {
    let home = dirs::home_dir()?;
    title_for_pid_in(&home, pid)
}

/// Read (or reuse) the title of one transcript. The cache is keyed by path
/// and file size so a growing transcript is re-read; unchanged files return
/// the cached value, including a cached `None`.
pub fn cached_transcript_title(path: &Path) -> Option<String> {
    let metadata = std::fs::metadata(path).ok()?;
    let size = metadata.len();
    {
        let cache = cache().lock().ok()?;
        if let Some((cached_size, title)) = cache.get(path)
            && *cached_size == size
        {
            return title.clone();
        }
    }
    let title = transcript_title(path, size);
    if let Ok(mut cache) = cache().lock() {
        cache.insert(path.to_path_buf(), (size, title.clone()));
    }
    title
}

/// Read the tail of a transcript and scan backwards for a `last-prompt` line
/// first, then the newest `ai-title` fallback.
pub fn transcript_title(path: &Path, size: u64) -> Option<String> {
    let mut file = File::open(path).ok()?;
    let tail_len = size.min(TAIL_BYTES);
    if tail_len > 0 {
        file.seek(SeekFrom::End(-(tail_len as i64))).ok()?;
    }
    let mut bytes = vec![0_u8; tail_len as usize];
    let mut read = 0;
    while read < bytes.len() {
        match file.read(&mut bytes[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(_) => return None,
        }
    }
    bytes.truncate(read);
    let text = String::from_utf8_lossy(&bytes);
    let mut ai_title: Option<String> = None;
    for line in text.lines().rev() {
        if line.contains("\"last-prompt\"")
            && let Ok(value) = serde_json::from_str::<serde_json::Value>(line)
            && value.get("type").and_then(|v| v.as_str()) == Some("last-prompt")
            && let Some(prompt) = value.get("lastPrompt").and_then(|v| v.as_str())
        {
            let first = prompt.lines().next().unwrap_or_default().trim();
            if !first.is_empty() && !first.starts_with('<') {
                return Some(first.to_owned());
            }
        }
        if line.contains("\"ai-title\"")
            && ai_title.is_none()
            && let Ok(value) = serde_json::from_str::<serde_json::Value>(line)
            && value.get("type").and_then(|v| v.as_str()) == Some("ai-title")
            && let Some(title) = value.get("aiTitle").and_then(|v| v.as_str())
            && !title.is_empty()
        {
            ai_title = Some(title.to_owned());
        }
    }
    ai_title
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_session(root: &Path, pid: i32, session_id: &str, cwd: &str) -> PathBuf {
        std::fs::create_dir_all(root.join(".claude/sessions")).unwrap();
        std::fs::write(
            root.join(".claude/sessions").join(format!("{pid}.json")),
            serde_json::json!({"sessionId": session_id, "cwd": cwd}).to_string(),
        )
        .unwrap();
        let project = root.join(".claude/projects").join(project_folder(cwd));
        std::fs::create_dir_all(&project).unwrap();
        let transcript = project.join(format!("{session_id}.jsonl"));
        std::fs::write(
            &transcript,
            [
                r#"{"type":"last-prompt","lastPrompt":"first prompt\nsecond line"}"#,
                r#"{"type":"ai-title","aiTitle":"older title"}"#,
                r#"{"type":"ai-title","aiTitle":"newer title"}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        transcript
    }

    #[test]
    fn project_folder_replaces_non_ascii_alphanumerics() {
        assert_eq!(project_folder("/Users/me/p"), "-Users-me-p");
        assert_eq!(project_folder("/tmp/你好"), "-tmp---");
    }

    #[test]
    fn reads_session_transcript_and_prefers_last_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let transcript = write_session(dir.path(), 42, "sess-1", "/Users/me/p");
        assert_eq!(
            title_for_pid_in(dir.path(), 42).as_deref(),
            Some("first prompt")
        );
        // Cached by path + size.
        assert_eq!(
            cached_transcript_title(&transcript).as_deref(),
            Some("first prompt")
        );
    }

    #[test]
    fn falls_back_to_newest_ai_title_and_skips_tag_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join(".claude/sessions")).unwrap();
        std::fs::write(
            root.join(".claude/sessions/7.json"),
            r#"{"sessionId":"s","cwd":"/x"}"#,
        )
        .unwrap();
        let project = root.join(".claude/projects/-x");
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(
            project.join("s.jsonl"),
            [
                r#"{"type":"ai-title","aiTitle":"older"}"#,
                r#"{"type":"last-prompt","lastPrompt":"<tag> ignored"}"#,
                r#"{"type":"ai-title","aiTitle":"newest"}"#,
            ]
            .join("\n"),
        )
        .unwrap();
        assert_eq!(title_for_pid_in(root, 7).as_deref(), Some("newest"));
    }

    #[test]
    fn missing_or_malformed_inputs_yield_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(title_for_pid_in(dir.path(), 99), None);
        std::fs::create_dir_all(dir.path().join(".claude/sessions")).unwrap();
        std::fs::write(dir.path().join(".claude/sessions/1.json"), "not json").unwrap();
        assert_eq!(title_for_pid_in(dir.path(), 1), None);
    }
}
