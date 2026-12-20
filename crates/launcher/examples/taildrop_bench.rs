//! Live Taildrop throughput comparison for a real online peer.
//!
//! Usage:
//!   cargo run -p launcher --example taildrop_bench -- --peer <name> [--mib 16] [--runs 3]
//!
//! It times the same payload through the direct PeerAPI path, the local API
//! `file-put` fallback, and the `tailscale file cp` CLI. Files are sent to the
//! real peer's Taildrop inbox; use a small `--mib` and your own peer.

use launcher_agent::core::CancellationToken;
use launcher_agent::taildrop::{NativeBackend, TaildropBackend, UploadMode};
use std::{
    fs::File,
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let mut peer = String::new();
    let mut mib = 16usize;
    let mut runs = 1usize;
    let mut socket = PathBuf::from("/var/run/tailscaled.socket");
    let mut cli = PathBuf::from("tailscale");
    let mut skip_cli = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--peer" => peer = args.next().unwrap_or_default(),
            "--mib" => mib = args.next().unwrap_or_default().parse()?,
            "--runs" => runs = args.next().unwrap_or_default().parse()?,
            "--socket" => socket = PathBuf::from(args.next().unwrap_or_default()),
            "--cli" => cli = PathBuf::from(args.next().unwrap_or_default()),
            "--no-cli" => skip_cli = true,
            "--help" | "-h" => {
                eprintln!(
                    "usage: taildrop_bench --peer NAME [--mib N] [--runs N] [--socket PATH] [--cli PATH] [--no-cli]"
                );
                return Ok(());
            }
            other => anyhow::bail!("unknown argument {other:?}"),
        }
    }
    if peer.trim().is_empty() {
        anyhow::bail!("--peer NAME is required");
    }
    if runs == 0 || mib == 0 {
        anyhow::bail!("--mib and --runs must be positive");
    }
    let backend = NativeBackend::new(socket.clone());
    let snapshot = backend.snapshot()?;
    let target = snapshot
        .targets
        .iter()
        .find(|target| {
            target
                .display_name()
                .to_lowercase()
                .contains(&peer.to_lowercase())
                || target
                    .dns_name
                    .to_lowercase()
                    .contains(&peer.to_lowercase())
                || target.stable_id.eq_ignore_ascii_case(&peer)
        })
        .ok_or_else(|| anyhow::anyhow!("no online Taildrop target matching {peer:?}"))?
        .clone();
    eprintln!(
        "target: {} ({}) PeerAPI {}",
        target.display_name(),
        target.stable_id,
        target
            .ordered_peer_api_urls()
            .first()
            .copied()
            .unwrap_or("missing")
    );

    let dir = tempfile::tempdir()?;
    let size = mib * 1024 * 1024;
    let source = dir.path().join("source.bin");
    let mut file = File::create(&source)?;
    let block = vec![0x5a_u8; 1024 * 1024];
    for _ in 0..mib {
        file.write_all(&block)?;
    }
    file.flush()?;
    let token = CancellationToken::default();

    let mut modes: Vec<(&str, UploadMode)> = vec![
        ("peerapi", UploadMode::PeerApi),
        ("localapi", UploadMode::LocalApi),
    ];
    if skip_cli {
        modes.truncate(modes.len());
    }

    for (name, mode) in &modes {
        let mode_backend = NativeBackend::with_mode(socket.clone(), *mode);
        for run in 0..runs {
            let unique_name = format!("maccer-taildrop-{}-{name}-{run}.bin", std::process::id());
            let path = dir.path().join(&unique_name);
            std::fs::hard_link(&source, &path)?;
            let outcome = mode_backend.upload_file(&target, &path, &token)?;
            report(name, run, outcome.bytes, outcome.elapsed);
            let _ = std::fs::remove_file(&path);
        }
    }

    if !skip_cli {
        let target_arg = format!("{}:", target.hostname.trim());
        // The CLI resolves hostnames from status; fall back to DNS if needed.
        for run in 0..runs {
            let unique_name = format!("maccer-taildrop-{}-cli-{run}.bin", std::process::id());
            let path = dir.path().join(&unique_name);
            std::fs::hard_link(&source, &path)?;
            let started = Instant::now();
            let status = Command::new(&cli)
                .args(["file", "cp", "--update-interval=0"])
                .arg(&path)
                .arg(&target_arg)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let elapsed = started.elapsed();
            match status {
                Ok(status) if status.success() => {
                    report("cli", run, size as u64, elapsed);
                }
                Ok(status) => eprintln!("cli run {run}: exited with {status}"),
                Err(error) => {
                    eprintln!("cli run {run}: could not run {}: {error}", cli.display());
                    break;
                }
            }
            let _ = std::fs::remove_file(&path);
        }
    }
    Ok(())
}

fn report(name: &str, run: usize, bytes: u64, elapsed: Duration) {
    let secs = elapsed.as_secs_f64().max(0.000_001);
    let mib = bytes as f64 / (1024.0 * 1024.0);
    println!(
        "{name:8} run {run}: {:.2} MiB/s ({:.2} MiB in {:.3} s)",
        mib / secs,
        mib,
        secs
    );
}
