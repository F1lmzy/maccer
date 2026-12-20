//! Pure Taildrop domain rules: local API JSON shapes, names, destinations and
//! human-readable transfer summaries. No sockets or filesystem mutations live
//! here, so every rule can be exercised by unit tests.

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    net::IpAddr,
    path::{Path, PathBuf},
    time::Duration,
};

pub const PROVIDER_ID: &str = "taildrop";
pub const COMMAND_ID: &str = "taildrop:files";
pub const COMMAND_PREFIX: &str = "taildrop:files";
pub const COMMAND_DESCRIPTION: &str =
    "Send files to Tailscale devices and manage incoming Taildrop files";
pub const COMMAND_SYMBOL: &str = "arrow.up.arrow.down";
pub const NOT_RUNNING: &str = "Tailscale isn't running";
pub const NOT_CONNECTED: &str = "Tailscale isn't connected to a tailnet";
pub const NO_TAILNET_CAP: &str = "Taildrop isn't enabled for this tailnet";
pub const SEND_CLIPBOARD: &str = "send-clipboard";
pub const SEND_FILE: &str = "send-file";
pub const SEND_PATH_FIELD: &str = "path";
pub const SAVE_FILE: &str = "save";
pub const DELETE_FILE: &str = "delete";
pub const OPEN_COMMAND: &str = "open";

/// Tailnet peer eligible for Taildrop (`TaildropTargetAvailable == 1`).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Target {
    pub stable_id: String,
    pub hostname: String,
    pub dns_name: String,
    pub os: String,
    pub ips: Vec<String>,
    pub peer_api_urls: Vec<String>,
    pub relay: String,
}

impl Target {
    pub fn display_name(&self) -> &str {
        let host = self.hostname.trim();
        if !host.is_empty() {
            return host;
        }
        let dns = self.dns_name.trim().trim_end_matches('.');
        if !dns.is_empty() {
            return dns;
        }
        &self.stable_id
    }

    pub fn primary_ip(&self) -> Option<&str> {
        self.ips
            .iter()
            .find(|ip| {
                ip.parse::<IpAddr>()
                    .map(|parsed| parsed.is_ipv4())
                    .unwrap_or(false)
            })
            .or_else(|| self.ips.first())
            .map(String::as_str)
    }

    /// PeerAPI URLs in the order the local API listed them, IPv4 before IPv6.
    pub fn ordered_peer_api_urls(&self) -> Vec<&str> {
        let mut urls: Vec<&str> = self.peer_api_urls.iter().map(String::as_str).collect();
        urls.sort_by_key(|url| if url.starts_with("http://[") { 1 } else { 0 });
        urls
    }
}

/// One file waiting in the daemon-owned Taildrop inbox.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct WaitingFile {
    #[serde(rename = "Name")]
    pub name: String,
    #[serde(rename = "Size")]
    pub size: u64,
}

#[derive(Debug, Deserialize)]
struct StatusDocument {
    #[serde(rename = "BackendState", default)]
    backend_state: String,
    #[serde(rename = "Peer", default)]
    peers: BTreeMap<String, PeerStatus>,
}

#[derive(Debug, Deserialize)]
struct PeerStatus {
    #[serde(rename = "ID", default)]
    stable_id: String,
    #[serde(rename = "HostName", default)]
    hostname: String,
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "OS", default)]
    os: String,
    #[serde(rename = "TailscaleIPs", default)]
    ips: Vec<String>,
    #[serde(rename = "PeerAPIURL", default)]
    peer_api_urls: Vec<String>,
    #[serde(rename = "Relay", default)]
    relay: String,
    #[serde(rename = "Online", default)]
    online: bool,
    #[serde(rename = "TaildropTarget", default)]
    taildrop_target: i32,
}

/// `ipnstate.TaildropTargetAvailable` in Tailscale 1.102.
const TAILDROP_TARGET_AVAILABLE: i32 = 1;

/// Parse `/localapi/v0/status` into available Taildrop targets.
///
/// Only peers Tailscale itself marks as available (`TaildropTarget == 1`) and
/// online are returned: offline or capability-less peers cannot accept a
/// direct PeerAPI upload. The backend state is reported as a user-facing error
/// rather than a mysterious empty list.
pub fn parse_targets(body: &[u8]) -> Result<Vec<Target>> {
    let status: StatusDocument = serde_json::from_slice(body)
        .map_err(|error| anyhow::anyhow!("Tailscale status response is invalid: {error}"))?;
    if status.backend_state != "Running" {
        if status.backend_state.is_empty() {
            bail!("{NOT_RUNNING}");
        }
        bail!("{NOT_RUNNING} (state: {})", status.backend_state);
    }
    let mut targets = Vec::new();
    for peer in status.peers.into_values() {
        if !peer.online || peer.taildrop_target != TAILDROP_TARGET_AVAILABLE {
            continue;
        }
        if peer.stable_id.trim().is_empty() {
            continue;
        }
        targets.push(Target {
            stable_id: peer.stable_id,
            hostname: peer.hostname,
            dns_name: peer.dns_name,
            os: peer.os,
            ips: peer.ips,
            peer_api_urls: peer.peer_api_urls,
            relay: peer.relay,
        });
    }
    targets.sort_by(|a, b| {
        a.display_name()
            .to_lowercase()
            .cmp(&b.display_name().to_lowercase())
            .then_with(|| a.stable_id.cmp(&b.stable_id))
    });
    Ok(targets)
}

/// Parse `/localapi/v0/files/` (`null` or an array of `{Name, Size}`).
pub fn parse_waiting_files(body: &[u8]) -> Result<Vec<WaitingFile>> {
    let raw: Option<Vec<WaitingFile>> = serde_json::from_slice(body)
        .map_err(|error| anyhow::anyhow!("Tailscale inbox response is invalid: {error}"))?;
    let mut files: Vec<WaitingFile> = raw
        .unwrap_or_default()
        .into_iter()
        .filter(|file| safe_filename(&file.name))
        .collect();
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

/// A base filename Taildrop and local filesystems both accept as one path
/// component. Tailscale rejects separators too; this is deliberately stricter
/// than the remote daemon so a server response can never choose a parent path.
pub fn safe_filename(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.chars().any(char::is_control)
}

/// Percent-encode one URL path segment. Taildrop filenames can contain spaces,
/// `#` and non-ASCII bytes; the local and peer API both unescape path segments.
pub fn encode_path_segment(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push('%');
            encoded.push(HEX[(byte >> 4) as usize] as char);
            encoded.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    encoded
}

/// Pick a non-existing destination in `dir`, appending ` (n)` before the
/// extension on conflict. Never overwrites an existing received file.
pub fn unique_destination(dir: &Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or(name);
    let extension = path.extension().and_then(|value| value.to_str());
    for index in 1..=10_000u32 {
        let candidate_name = match extension {
            Some(extension) => format!("{stem} ({index}).{extension}"),
            None => format!("{stem} ({index})"),
        };
        let candidate = dir.join(candidate_name);
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{name} (copy)"))
}

/// Format a byte count in binary units, keeping one decimal for MiB/GiB.
pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let value = bytes as f64;
    if value >= GIB {
        format!("{:.1} GiB", value / GIB)
    } else if value >= MIB {
        format!("{:.1} MiB", value / MIB)
    } else if value >= KIB {
        format!("{:.1} KiB", value / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Decimal transfer rate used in action summaries (`MB/s`, like Finder).
pub fn format_rate(bytes: u64, elapsed: Duration) -> String {
    let seconds = elapsed.as_secs_f64();
    if !seconds.is_finite() || seconds <= 0.0 {
        return "0.0 MB/s".into();
    }
    format!("{:.1} MB/s", bytes as f64 / 1_000_000.0 / seconds)
}

/// The full completion line shown after a successful send.
pub fn sent_message(target: &str, name: &str, bytes: u64, elapsed: Duration) -> String {
    format!(
        "Sent {name} to {target} ({}, {})",
        format_bytes(bytes),
        format_rate(bytes, elapsed)
    )
}

/// Expand `~`/`~/...`, then require an absolute path without parent traversal
/// or control characters. Used for configured and typed paths.
pub fn expand_path(text: &str, home: &Path, label: &str) -> Result<PathBuf> {
    let text = text.trim();
    if text.is_empty()
        || text.len() > 4096
        || text.contains('\0')
        || text.chars().any(char::is_control)
    {
        bail!("{label} must be a non-empty path without control characters");
    }
    let path = if text == "~" {
        home.to_path_buf()
    } else if let Some(relative) = text.strip_prefix("~/") {
        home.join(relative.trim_start_matches('/'))
    } else {
        PathBuf::from(text)
    };
    let traverses_parent = path
        .components()
        .any(|component| component == std::path::Component::ParentDir);
    if !path.is_absolute() || traverses_parent {
        bail!("{label} must be absolute or start with ~/, without '..'");
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn status(backend: &str, peers: serde_json::Value) -> Vec<u8> {
        serde_json::to_vec(&json!({
            "BackendState": backend,
            "Peer": peers,
        }))
        .unwrap()
    }

    #[test]
    fn status_selects_only_online_available_taildrop_targets() {
        let body = status(
            "Running",
            json!({
                "key-a": {
                    "ID": "stable-a",
                    "HostName": "Zed",
                    "DNSName": "zed.tail.ts.net.",
                    "OS": "linux",
                    "TailscaleIPs": ["100.2.0.1", "fd7a::1"],
                    "PeerAPIURL": ["http://100.2.0.1:4000", "http://[fd7a::1]:4001"],
                    "Relay": "sin",
                    "Online": true,
                    "TaildropTarget": 1
                },
                "key-b": {
                    "ID": "stable-b",
                    "HostName": "Offline",
                    "Online": false,
                    "TaildropTarget": 1
                },
                "key-c": {
                    "ID": "stable-c",
                    "HostName": "NoCap",
                    "Online": true,
                    "TaildropTarget": 5
                }
            }),
        );
        let targets = parse_targets(&body).unwrap();
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].stable_id, "stable-a");
        assert_eq!(targets[0].display_name(), "Zed");
        assert_eq!(targets[0].primary_ip(), Some("100.2.0.1"));
        assert_eq!(
            targets[0].ordered_peer_api_urls(),
            ["http://100.2.0.1:4000", "http://[fd7a::1]:4001"]
        );
    }

    #[test]
    fn status_without_running_backend_is_an_explicit_unavailable_error() {
        let body = status("Stopped", json!({}));
        assert!(
            parse_targets(&body)
                .unwrap_err()
                .to_string()
                .contains(NOT_RUNNING)
        );
        let body = status("NeedsLogin", json!({}));
        assert!(
            parse_targets(&body)
                .unwrap_err()
                .to_string()
                .contains("NeedsLogin")
        );
        assert!(parse_targets(b"not json").is_err());
    }

    #[test]
    fn inbox_parses_null_arrays_filters_unsafe_names_and_sorts() {
        assert!(parse_waiting_files(b"null").unwrap().is_empty());
        let body = serde_json::to_vec(&json!([
            {"Name": "b.txt", "Size": 12},
            {"Name": "a.txt", "Size": 0},
            {"Name": "../escape", "Size": 4},
            {"Name": "bad\nname", "Size": 4},
            {"Name": "", "Size": 4}
        ]))
        .unwrap();
        let files = parse_waiting_files(&body).unwrap();
        assert_eq!(
            files,
            [
                WaitingFile {
                    name: "a.txt".into(),
                    size: 0
                },
                WaitingFile {
                    name: "b.txt".into(),
                    size: 12
                }
            ]
        );
    }

    #[test]
    fn names_paths_and_encoding_match_the_peer_api_segment_contract() {
        assert!(safe_filename("report final.pdf"));
        assert!(safe_filename("café 🦀.txt"));
        for bad in ["", ".", "..", "a/b", "a\\b", "nul\0", "line\nbreak"] {
            assert!(!safe_filename(bad), "accepted {bad:?}");
        }
        assert_eq!(encode_path_segment("a b#c/é"), "a%20b%23c%2F%C3%A9");
        let home = Path::new("/Users/me");
        assert_eq!(
            expand_path("~/Downloads/a b.zip", home, "path").unwrap(),
            Path::new("/Users/me/Downloads/a b.zip")
        );
        for bad in ["relative", "~/../other", "/tmp/\u{7}", ""] {
            assert!(expand_path(bad, home, "path").is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn destination_conflicts_get_numbered_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("photo.jpg"), b"old").unwrap();
        assert_eq!(
            unique_destination(dir.path(), "photo.png"),
            dir.path().join("photo.png")
        );
        assert_eq!(
            unique_destination(dir.path(), "photo.jpg"),
            dir.path().join("photo (1).jpg")
        );
        std::fs::write(dir.path().join("photo (1).jpg"), b"old").unwrap();
        assert_eq!(
            unique_destination(dir.path(), "photo.jpg"),
            dir.path().join("photo (2).jpg")
        );
    }

    #[test]
    fn transfer_summaries_are_bounded_and_human_readable() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.0 MiB");
        assert_eq!(format_rate(10_000_000, Duration::from_secs(2)), "5.0 MB/s");
        assert!(
            sent_message("laptop", "a.bin", 1024, Duration::from_millis(10))
                .contains("Sent a.bin to laptop")
        );
    }
}
