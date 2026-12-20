//! Throughput contract for the Taildrop send path.
//!
//! The production path streams a file straight from its descriptor to the
//! target's PeerAPI TCP socket. This test runs the real `NativeBackend` HTTP
//! upload against a loopback PeerAPI server and compares it with the kernel's
//! raw `sendfile`/socket baseline for the same bytes. Both sides wait until the
//! server has drained the complete body and acknowledged it, so the baseline
//! cannot appear faster by returning before the receiver is done. Best-of-five
//! alternating trials smooth scheduler noise; the contract fails if the
//! protocol layer leaves more than 15% on the table, or if loopback transfer
//! falls below 50 MiB/s in an unoptimized test build.

use launcher_agent::core::CancellationToken;
use launcher_agent::taildrop::{NativeBackend, TaildropBackend, Target, UploadMode};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::io::AsRawFd,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const PAYLOAD_BYTES: usize = 64 * 1024 * 1024;
const MIB: f64 = 1024.0 * 1024.0;
const TRIALS: usize = 5;

fn payload_file() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("taildrop-bench.bin");
    let mut file = File::create(&path).unwrap();
    let block = vec![0x5a_u8; 1024 * 1024];
    for _ in 0..(PAYLOAD_BYTES / block.len()) {
        file.write_all(&block).unwrap();
    }
    file.flush().unwrap();
    (dir, path)
}

fn drain_request(reader: &mut BufReader<TcpStream>, request_headers: bool) -> usize {
    let mut content_length = PAYLOAD_BYTES;
    if request_headers {
        content_length = 0;
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" || line == "\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                content_length = value.trim().parse().unwrap();
            }
        }
    }
    let mut remaining = content_length;
    let mut buffer = vec![0u8; 1024 * 1024];
    while remaining > 0 {
        let wanted = remaining.min(buffer.len());
        let read = reader.read(&mut buffer[..wanted]).unwrap();
        assert!(read > 0, "sender ended before Content-Length");
        remaining -= read;
    }
    content_length
}

fn upload_trial(path: &Path) -> (Duration, usize) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let total = Arc::new(Mutex::new(0usize));
    let recorded = total.clone();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::with_capacity(1024 * 1024, stream.try_clone().unwrap());
        *recorded.lock().unwrap() = drain_request(&mut reader, true);
        let mut stream = stream;
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\n{}\n")
            .unwrap();
        stream.flush().unwrap();
    });
    let target = Target {
        stable_id: "bench".into(),
        hostname: "bench-peer".into(),
        dns_name: "bench-peer.tail.ts.net.".into(),
        os: "linux".into(),
        ips: vec![addr.ip().to_string()],
        peer_api_urls: vec![format!("http://{addr}")],
        relay: "local".into(),
    };
    let backend = NativeBackend::with_mode(PathBuf::from("/nonexistent"), UploadMode::PeerApi);
    let outcome = backend
        .upload_file(&target, path, &CancellationToken::default())
        .unwrap();
    server.join().unwrap();
    let received = *total.lock().unwrap();
    assert_eq!(outcome.bytes as usize, PAYLOAD_BYTES);
    assert_eq!(received, PAYLOAD_BYTES);
    (outcome.elapsed, received)
}

fn baseline_trial(path: &Path) -> (Duration, usize) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::with_capacity(1024 * 1024, stream.try_clone().unwrap());
        let received = drain_request(&mut reader, false);
        let mut stream = stream;
        stream.write_all(b"x").unwrap();
        stream.flush().unwrap();
        received
    });
    let file = File::open(path).unwrap();
    let mut stream = TcpStream::connect(addr).unwrap();
    let _ = stream.set_nodelay(true);
    let started = Instant::now();
    #[cfg(target_os = "macos")]
    {
        let mut offset = 0i64;
        let total = PAYLOAD_BYTES as i64;
        while offset < total {
            let mut len = (total - offset) as libc::off_t;
            let result = unsafe {
                libc::sendfile(
                    file.as_raw_fd(),
                    stream.as_raw_fd(),
                    offset as libc::off_t,
                    &mut len,
                    std::ptr::null_mut(),
                    0,
                )
            };
            if result == -1 {
                let error = std::io::Error::last_os_error();
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                ) {
                    continue;
                }
                panic!("baseline sendfile failed: {error}");
            }
            if len <= 0 {
                break;
            }
            offset += len as i64;
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let mut reader = BufReader::with_capacity(1024 * 1024, &file);
        let mut buffer = vec![0u8; 1024 * 1024];
        let mut remaining = PAYLOAD_BYTES;
        while remaining > 0 {
            let wanted = remaining.min(buffer.len());
            let read = reader.read(&mut buffer[..wanted]).unwrap();
            assert!(read > 0);
            stream.write_all(&buffer[..read]).unwrap();
            remaining -= read;
        }
    }
    let mut ack = [0u8; 1];
    stream.read_exact(&mut ack).unwrap();
    let elapsed = started.elapsed();
    let received = server.join().unwrap();
    assert_eq!(received, PAYLOAD_BYTES);
    (elapsed, received)
}

#[test]
fn peer_api_upload_reaches_the_raw_loopback_transport_ceiling() {
    let (_dir, path) = payload_file();
    let mut best_upload = Duration::MAX;
    let mut best_baseline = Duration::MAX;
    for _ in 0..TRIALS {
        let (upload, _) = upload_trial(&path);
        best_upload = best_upload.min(upload);
        let (baseline, _) = baseline_trial(&path);
        best_baseline = best_baseline.min(baseline);
    }
    let best_upload = best_upload.max(Duration::from_nanos(1));
    let best_baseline = best_baseline.max(Duration::from_nanos(1));
    let upload_rate = PAYLOAD_BYTES as f64 / best_upload.as_secs_f64() / MIB;
    let baseline_rate = PAYLOAD_BYTES as f64 / best_baseline.as_secs_f64() / MIB;
    let efficiency = upload_rate / baseline_rate;
    eprintln!(
        "taildrop upload (best of {TRIALS}): {upload_rate:.1} MiB/s in {:.2} ms; raw sendfile baseline: {baseline_rate:.1} MiB/s in {:.2} ms; upload is {:.1}% of raw baseline",
        best_upload.as_secs_f64() * 1000.0,
        best_baseline.as_secs_f64() * 1000.0,
        efficiency * 100.0
    );
    // The production path includes a tiny HTTP head/tail around the same
    // zero-copy body stream, so it must stay within 15% of raw sendfile and
    // deliver at least 50 MiB/s even in an unoptimized test build.
    assert!(
        efficiency >= 0.85,
        "Taildrop upload {upload_rate:.1} MiB/s is more than 15% below the raw sendfile baseline {baseline_rate:.1} MiB/s"
    );
    assert!(
        upload_rate >= 50.0,
        "Taildrop upload only reached {upload_rate:.1} MiB/s on loopback"
    );
}
